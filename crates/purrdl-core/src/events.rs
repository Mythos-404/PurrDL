use crate::config::{AppConfig, PostCompleteAction};
use crate::model::{EngineSnapshot, EngineTick, TaskId};
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub enum EngineEvent {
    Snapshot(EngineSnapshot),
    Tick(EngineTick),
    AllTasksFinished {
        action: PostCompleteAction,
    },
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
