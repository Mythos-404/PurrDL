//! Core multi-threaded download engine for PurrDL.

pub mod config;
pub mod engine;
pub mod error;
pub mod events;
pub mod limiter;
pub mod model;
pub mod storage;
pub mod worker;
pub mod writer;

pub use config::{AppConfig, CloseAction, ThemePreference};
pub use engine::EngineHandle;
pub use error::{CoreError, CoreResult};
pub use events::EngineEvent;
pub use model::{
    EngineSnapshot, GlobalStats, HeuristicInfo, HeuristicPhase, HostProfile, Segment, TaskId,
    TaskOptions, TaskRecord, TaskSnapshot, TaskStatus,
};
pub use worker::WorkerTuning;
