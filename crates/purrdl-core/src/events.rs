use crate::config::AppConfig;
use crate::model::{EngineSnapshot, TaskId};
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub enum EngineEvent {
    Snapshot(EngineSnapshot),
    TaskAdded(TaskId),
    TaskStarted(TaskId),
    TaskPaused(TaskId),
    TaskCompleted {
        id: TaskId,
        path: PathBuf,
        filename: String,
    },
    TaskSkipped {
        id: TaskId,
        path: PathBuf,
        filename: String,
        total_length: u64,
    },
    TaskError {
        id: TaskId,
        message: String,
    },
    TaskRemoved(TaskId),
    ConfigUpdated(AppConfig),
}
