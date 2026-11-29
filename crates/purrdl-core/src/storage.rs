use crate::config::AppConfig;
use crate::error::{CoreError, CoreResult};
use crate::model::{HostProfile, TaskId, TaskRecord};
use redb::{Database, ReadableTable, ReadableTableMetadata, TableDefinition};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const TASKS_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("tasks");
const CONFIG_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("config");
const HOSTS_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("hosts");
const APP_CONFIG_KEY: &str = "app_config";
const REDB_CACHE_SIZE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone)]
pub struct Storage {
    db: Arc<Database>,
    hosts_count: Arc<AtomicUsize>,
}

impl Storage {
    pub fn open(path: impl AsRef<Path>) -> CoreResult<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        let db = Database::builder()
            .set_cache_size(REDB_CACHE_SIZE_BYTES)
            .create(path)
            .map_err(|e| CoreError::Storage(e.to_string()))?;

        let initial_hosts: usize;
        let write_txn = db
            .begin_write()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        {
            let _ = write_txn
                .open_table(TASKS_TABLE)
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            let _ = write_txn
                .open_table(CONFIG_TABLE)
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            let hosts_table = write_txn
                .open_table(HOSTS_TABLE)
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            initial_hosts = hosts_table
                .len()
                .map_err(|e| CoreError::Storage(e.to_string()))?
                as usize;
        }
        write_txn
            .commit()
            .map_err(|e| CoreError::Storage(e.to_string()))?;

        Ok(Self {
            db: Arc::new(db),
            hosts_count: Arc::new(AtomicUsize::new(initial_hosts)),
        })
    }

    pub fn host_profiles_count(&self) -> usize {
        self.hosts_count.load(Ordering::Relaxed)
    }

    pub fn load_config(&self) -> CoreResult<Option<AppConfig>> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        let table = read_txn
            .open_table(CONFIG_TABLE)
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        let Some(value) = table
            .get(APP_CONFIG_KEY)
            .map_err(|e| CoreError::Storage(e.to_string()))?
        else {
            return Ok(None);
        };
        let cfg: AppConfig =
            serde_json::from_slice(value.value()).map_err(|e| CoreError::Storage(e.to_string()))?;
        Ok(Some(cfg.normalized()))
    }

    pub fn save_config(&self, config: &AppConfig) -> CoreResult<()> {
        let bytes = serde_json::to_vec(config).map_err(|e| CoreError::Storage(e.to_string()))?;
        let write_txn = self
            .db
            .begin_write()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        {
            let mut table = write_txn
                .open_table(CONFIG_TABLE)
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            table
                .insert(APP_CONFIG_KEY, bytes.as_slice())
                .map_err(|e| CoreError::Storage(e.to_string()))?;
        }
        write_txn
            .commit()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn load_all_tasks(&self) -> CoreResult<Vec<TaskRecord>> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        let table = read_txn
            .open_table(TASKS_TABLE)
            .map_err(|e| CoreError::Storage(e.to_string()))?;

        let mut tasks = Vec::new();
        for entry in table
            .iter()
            .map_err(|e| CoreError::Storage(e.to_string()))?
        {
            let (_, value) = entry.map_err(|e| CoreError::Storage(e.to_string()))?;
            match serde_json::from_slice::<TaskRecord>(value.value()) {
                Ok(task) => tasks.push(task),
                Err(err) => tracing::warn!("skipping corrupted task record in redb: {err}"),
            }
        }
        tasks.sort_by_key(|a| std::cmp::Reverse(a.created_at_ms));
        Ok(tasks)
    }

    pub fn save_task(&self, task: &TaskRecord) -> CoreResult<()> {
        self.save_tasks_batch(std::slice::from_ref(task))
    }

    pub fn save_tasks_batch(&self, tasks: &[TaskRecord]) -> CoreResult<()> {
        if tasks.is_empty() {
            return Ok(());
        }
        let mut encoded = Vec::with_capacity(tasks.len());
        for task in tasks {
            let bytes = serde_json::to_vec(task).map_err(|e| CoreError::Storage(e.to_string()))?;
            encoded.push((task.id.as_str(), bytes));
        }
        let write_txn = self
            .db
            .begin_write()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        {
            let mut table = write_txn
                .open_table(TASKS_TABLE)
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            for (id, bytes) in &encoded {
                table
                    .insert(*id, bytes.as_slice())
                    .map_err(|e| CoreError::Storage(e.to_string()))?;
            }
        }
        write_txn
            .commit()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn delete_task(&self, id: &TaskId) -> CoreResult<()> {
        let write_txn = self
            .db
            .begin_write()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        {
            let mut table = write_txn
                .open_table(TASKS_TABLE)
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            table
                .remove(id.as_str())
                .map_err(|e| CoreError::Storage(e.to_string()))?;
        }
        write_txn
            .commit()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn load_host_profile(&self, host: &str) -> CoreResult<Option<HostProfile>> {
        let key = host.to_ascii_lowercase();
        let read_txn = self
            .db
            .begin_read()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        let table = read_txn
            .open_table(HOSTS_TABLE)
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        let Some(value) = table
            .get(key.as_str())
            .map_err(|e| CoreError::Storage(e.to_string()))?
        else {
            return Ok(None);
        };
        let profile: HostProfile =
            serde_json::from_slice(value.value()).map_err(|e| CoreError::Storage(e.to_string()))?;
        Ok(Some(profile))
    }

    pub fn save_host_profile(&self, profile: &HostProfile) -> CoreResult<()> {
        let key = profile.host.to_ascii_lowercase();
        let bytes = serde_json::to_vec(profile).map_err(|e| CoreError::Storage(e.to_string()))?;
        let new_len: usize;
        let write_txn = self
            .db
            .begin_write()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        {
            let mut table = write_txn
                .open_table(HOSTS_TABLE)
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            table
                .insert(key.as_str(), bytes.as_slice())
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            new_len = table.len().map_err(|e| CoreError::Storage(e.to_string()))? as usize;
        }
        write_txn
            .commit()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        self.hosts_count.store(new_len, Ordering::Relaxed);
        Ok(())
    }

    pub fn list_host_profiles(&self) -> CoreResult<Vec<HostProfile>> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        let table = read_txn
            .open_table(HOSTS_TABLE)
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        let mut profiles = Vec::new();
        for entry in table
            .iter()
            .map_err(|e| CoreError::Storage(e.to_string()))?
        {
            let (_, value) = entry.map_err(|e| CoreError::Storage(e.to_string()))?;
            if let Ok(profile) = serde_json::from_slice::<HostProfile>(value.value()) {
                profiles.push(profile);
            }
        }
        profiles.sort_by_key(|p| std::cmp::Reverse(p.updated_at_ms));
        Ok(profiles)
    }

    pub fn clear_host_profiles(&self) -> CoreResult<usize> {
        let keys: Vec<String> = self
            .list_host_profiles()?
            .into_iter()
            .map(|p| p.host.to_ascii_lowercase())
            .collect();
        let count = keys.len();
        if count == 0 {
            return Ok(0);
        }
        let write_txn = self
            .db
            .begin_write()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        {
            let mut table = write_txn
                .open_table(HOSTS_TABLE)
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            for k in &keys {
                let _ = table.remove(k.as_str());
            }
        }
        write_txn
            .commit()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        self.hosts_count.store(0, Ordering::Relaxed);
        Ok(count)
    }
}
