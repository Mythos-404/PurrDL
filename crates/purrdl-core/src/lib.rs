//! Core multi-threaded download engine for PurrDL.

pub mod bt;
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

pub use config::{
    AppConfig, CloseAction, DEFAULT_USER_AGENT, FileConflictPolicy, RpcEndpointInfo,
    ThemePreference,
};
pub use engine::EngineHandle;
pub use error::{CoreError, CoreResult};
pub use events::EngineEvent;
pub use model::{
    BtInfo, EngineSnapshot, GlobalStats, HeuristicInfo, HeuristicPhase, HostProfile, Segment,
    TaskId, TaskKind, TaskOptions, TaskRecord, TaskSnapshot, TaskStatus,
};
pub use worker::WorkerTuning;
