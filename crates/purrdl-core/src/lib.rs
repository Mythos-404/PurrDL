//! Core multi-threaded download engine for PurrDL.

pub mod bt;
pub mod checksum;
pub mod config;
pub mod engine;
pub mod error;
pub mod events;
pub mod format;
pub mod limiter;
pub mod model;
pub mod storage;
pub mod worker;
pub mod writer;

pub use bt::{TorrentFileEntry, TorrentPreview, preview_torrent_bytes};
pub use checksum::{ChecksumAlgo, ChecksumSpec, verify_file_checksum};
pub use config::{
    AppConfig, CategoryRule, CloseAction, DEFAULT_PUBLIC_TRACKERS, DEFAULT_USER_AGENT,
    FileConflictPolicy, IpcEndpointInfo, PostCompleteAction, RpcEndpointInfo, ThemePreference,
    WindowBoundsConfig,
};
pub use engine::EngineHandle;
pub use error::{CoreError, CoreResult};
pub use events::EngineEvent;
pub use model::{
    BtInfo, EngineSnapshot, EngineTick, GlobalStats, HeuristicInfo, HeuristicPhase, HostProfile,
    MirrorSnapshot, QueuePositionHow, Segment, TaskFileSnapshot, TaskId, TaskKind, TaskOptionPatch,
    TaskOptions, TaskRecord, TaskSnapshot, TaskStatus,
};
pub use worker::{CancelReason, WorkerTuning};
pub use writer::{ensure_disk_space, query_available_disk_space};
