use directories::{ProjectDirs, UserDirs};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const DEFAULT_USER_AGENT: &str = concat!("PurrDL/", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreference {
    System,
    #[default]
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CloseAction {
    #[default]
    MinimizeToTray,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FileConflictPolicy {
    #[default]
    Rename,
    Skip,
    Overwrite,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AppConfig {
    pub download_dir: PathBuf,
    pub max_concurrent_downloads: usize,
    pub default_splits: usize,
    pub lazy_ramp_up: bool,
    pub heuristic_max_splits: usize,
    /// Bytes/sec, 0 = unlimited.
    pub max_overall_download_limit: u64,
    /// Bytes/sec, 0 = unlimited.
    pub max_task_download_limit: u64,
    pub rpc_enabled: bool,
    pub rpc_listen_addr: String,
    pub rpc_secret: String,
    pub close_action: CloseAction,
    pub start_minimized: bool,
    pub theme: ThemePreference,
    pub user_agent: String,
    pub proxy: Option<String>,
    /// Show OS notification when a download completes.
    pub notify_on_complete: bool,
    /// Show OS notification when a download fails.
    pub notify_on_error: bool,
    /// Show OS notification when a task is pushed via Aria2 JSON-RPC.
    pub notify_on_rpc_push: bool,
    /// Launch PurrDL minimized at Windows login.
    pub auto_start: bool,
    /// Enable BitTorrent / Magnet support.
    pub bt_enabled: bool,
    /// Enable DHT network for peer discovery.
    pub bt_enable_dht: bool,
    /// Listening port for BitTorrent (0 = auto-assigned).
    pub bt_listen_port: u16,
    /// Keep seeding after a BitTorrent download finishes.
    pub bt_seed_after_complete: bool,
    /// Bytes/sec upload limit for BitTorrent, 0 = unlimited.
    pub bt_max_upload_limit: u64,
    /// Action when a target filename already exists on disk.
    pub file_conflict_policy: FileConflictPolicy,
}

impl Default for AppConfig {
    fn default() -> Self {
        let download_dir = UserDirs::new()
            .and_then(|u| u.download_dir().map(|p| p.to_path_buf()))
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));

        Self {
            download_dir,
            max_concurrent_downloads: 3,
            default_splits: 8,
            lazy_ramp_up: true,
            heuristic_max_splits: 32,
            max_overall_download_limit: 0,
            max_task_download_limit: 0,
            rpc_enabled: true,
            rpc_listen_addr: "127.0.0.1:6800".to_string(),
            rpc_secret: String::new(),
            close_action: CloseAction::MinimizeToTray,
            start_minimized: false,
            theme: ThemePreference::Dark,
            user_agent: DEFAULT_USER_AGENT.to_string(),
            proxy: None,
            notify_on_complete: true,
            notify_on_error: true,
            notify_on_rpc_push: true,
            auto_start: false,
            bt_enabled: true,
            bt_enable_dht: true,
            bt_listen_port: 0,
            bt_seed_after_complete: false,
            bt_max_upload_limit: 0,
            file_conflict_policy: FileConflictPolicy::Rename,
        }
    }
}

impl AppConfig {
    pub fn default_data_dir() -> PathBuf {
        ProjectDirs::from("io", "purrdl", "PurrDL")
            .map(|p| p.data_local_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".purrdl-data"))
    }

    pub fn default_db_path() -> PathBuf {
        Self::default_data_dir().join("purrdl.redb")
    }

    pub fn cli_db_path() -> PathBuf {
        Self::default_data_dir().join("purrdl-cli.redb")
    }

    pub fn rpc_endpoint_path() -> PathBuf {
        Self::default_data_dir().join("rpc-endpoint.json")
    }

    pub fn normalized(mut self) -> Self {
        self.max_concurrent_downloads = self.max_concurrent_downloads.clamp(1, 32);
        self.default_splits = self.default_splits.clamp(1, 32);
        self.heuristic_max_splits = self.heuristic_max_splits.clamp(2, 32);
        if self.rpc_listen_addr.trim().is_empty() {
            self.rpc_listen_addr = "127.0.0.1:6800".to_string();
        }
        if self.user_agent.trim().is_empty() {
            self.user_agent = DEFAULT_USER_AGENT.to_string();
        }
        if let Some(ref p) = self.proxy
            && p.trim().is_empty()
        {
            self.proxy = None;
        }
        self
    }
}

/// Lock-free runtime discovery file written by the desktop daemon so the CLI
/// and secondary instances can locate the active Aria2 JSON-RPC endpoint without
/// contending on `purrdl.redb`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RpcEndpointInfo {
    pub url: String,
    #[serde(default)]
    pub secret: String,
}

impl RpcEndpointInfo {
    pub fn save_default(&self) -> std::io::Result<()> {
        let path = AppConfig::rpc_endpoint_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let data = serde_json::to_vec_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, data)?;
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::copy(&tmp, &path);
            let _ = std::fs::remove_file(&tmp);
        }
        Ok(())
    }

    pub fn load_default() -> Option<Self> {
        let path = AppConfig::rpc_endpoint_path();
        let bytes = std::fs::read(path).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn remove_default() {
        let _ = std::fs::remove_file(AppConfig::rpc_endpoint_path());
    }
}
