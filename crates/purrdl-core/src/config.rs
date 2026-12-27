use directories::{ProjectDirs, UserDirs};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const DEFAULT_PUBLIC_TRACKERS: &[&str] = &[
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://open.stealth.si:80/announce",
    "udp://tracker.torrent.eu.org:451/announce",
    "udp://tracker.moeking.me:6969/announce",
    "udp://explodie.org:6969/announce",
    "udp://exodus.desync.com:6969/announce",
    "http://tracker.opentrackr.org:1337/announce",
    "udp://open.demonii.com:1337/announce",
    "udp://tracker-udp.gbitt.info:80/announce",
    "https://tracker.tamersunion.org:443/announce",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WindowBoundsConfig {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CategoryRule {
    pub name: String,
    pub subdir: String,
    pub extensions: Vec<String>,
}

impl CategoryRule {
    pub fn default_rules() -> Vec<Self> {
        [
            ("压缩包", "Archives", "zip rar 7z tar gz bz2 xz zst tgz"),
            (
                "程序与镜像",
                "Programs",
                "exe msi msix appx iso img dmg pkg deb rpm apk",
            ),
            ("视频", "Videos", "mp4 mkv webm avi mov wmv flv ts m4v"),
            ("音频", "Music", "mp3 flac wav aac ogg m4a opus wma"),
            (
                "文档",
                "Documents",
                "pdf epub mobi azw3 doc docx xls xlsx ppt pptx txt md csv",
            ),
        ]
        .into_iter()
        .map(|(name, subdir, extensions)| Self {
            name: name.into(),
            subdir: subdir.into(),
            extensions: extensions
                .split_ascii_whitespace()
                .map(String::from)
                .collect(),
        })
        .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PostCompleteAction {
    #[default]
    None,
    Quit,
    Sleep,
    Shutdown,
}

fn default_max_retries() -> u32 {
    3
}
fn default_retry_wait_secs() -> u64 {
    3
}
fn default_start_minute() -> u16 {
    9 * 60
}
fn default_end_minute() -> u16 {
    18 * 60
}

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
    #[serde(default)]
    pub window_bounds: Option<WindowBoundsConfig>,
    #[serde(default)]
    pub sidebar_collapsed: bool,
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    #[serde(default = "default_retry_wait_secs")]
    pub retry_wait_secs: u64,
    #[serde(default)]
    pub bt_trackers: Vec<String>,
    #[serde(default)]
    pub auto_categorize: bool,
    #[serde(default = "CategoryRule::default_rules")]
    pub category_rules: Vec<CategoryRule>,
    #[serde(default)]
    pub schedule_limit_enabled: bool,
    #[serde(default = "default_start_minute")]
    pub schedule_start_minute: u16,
    #[serde(default = "default_end_minute")]
    pub schedule_end_minute: u16,
    #[serde(default)]
    pub schedule_download_limit: u64,
    #[serde(default)]
    pub assoc_torrent: bool,
    #[serde(default)]
    pub assoc_magnet: bool,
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
            window_bounds: None,
            sidebar_collapsed: false,
            max_retries: default_max_retries(),
            retry_wait_secs: default_retry_wait_secs(),
            bt_trackers: Vec::new(),
            auto_categorize: false,
            category_rules: CategoryRule::default_rules(),
            schedule_limit_enabled: false,
            schedule_start_minute: default_start_minute(),
            schedule_end_minute: default_end_minute(),
            schedule_download_limit: 0,
            assoc_torrent: false,
            assoc_magnet: false,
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

    pub fn ipc_endpoint_path() -> PathBuf {
        Self::default_data_dir().join("ipc-endpoint.json")
    }

    pub fn resolve_download_dir(&self, explicit_dir: Option<&Path>, filename: &str) -> PathBuf {
        if let Some(dir) = explicit_dir.filter(|dir| !dir.as_os_str().is_empty()) {
            return dir.to_path_buf();
        }
        let path = Path::new(filename);
        if self.auto_categorize
            && let Some(ext) = path.extension().and_then(|s| s.to_str())
        {
            let compressed_tar = ["gz", "xz", "zst", "bz2"]
                .iter()
                .any(|e| ext.eq_ignore_ascii_case(e))
                && path
                    .file_stem()
                    .and_then(|stem| Path::new(stem).extension())
                    .is_some_and(|e| e.eq_ignore_ascii_case("tar"));
            for rule in &self.category_rules {
                if rule.extensions.iter().any(|e| {
                    let e = e.trim().trim_start_matches('.');
                    e.eq_ignore_ascii_case(ext) || (compressed_tar && e.eq_ignore_ascii_case("tar"))
                }) {
                    return self.download_dir.join(&rule.subdir);
                }
            }
        }
        self.download_dir.clone()
    }

    pub fn effective_download_limit_at(&self, minutes_since_midnight: u16) -> u64 {
        let (start, end) = (self.schedule_start_minute, self.schedule_end_minute);
        let in_window = if start < end {
            (start..end).contains(&minutes_since_midnight)
        } else {
            // Includes start == end, i.e. a full day.
            minutes_since_midnight >= start || minutes_since_midnight < end
        };
        if self.schedule_limit_enabled && in_window {
            self.schedule_download_limit
        } else {
            self.max_overall_download_limit
        }
    }

    pub fn normalized(mut self) -> Self {
        self.max_retries = self.max_retries.min(20);
        self.retry_wait_secs = self.retry_wait_secs.min(60);
        self.schedule_start_minute = self.schedule_start_minute.min(1439);
        self.schedule_end_minute = self.schedule_end_minute.min(1439);
        if self.category_rules.is_empty() {
            self.category_rules = CategoryRule::default_rules();
        }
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
        save_endpoint(&AppConfig::rpc_endpoint_path(), self)
    }

    pub fn load_default() -> Option<Self> {
        load_endpoint(&AppConfig::rpc_endpoint_path())
    }

    pub fn remove_default() {
        remove_endpoint(&AppConfig::rpc_endpoint_path());
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IpcEndpointInfo {
    pub addr: String,
    pub token: String,
    pub pid: u32,
}

impl IpcEndpointInfo {
    pub fn save_default(&self) -> std::io::Result<()> {
        save_endpoint(&AppConfig::ipc_endpoint_path(), self)
    }

    pub fn load_default() -> Option<Self> {
        load_endpoint(&AppConfig::ipc_endpoint_path())
    }

    pub fn remove_default() {
        remove_endpoint(&AppConfig::ipc_endpoint_path());
    }
}

fn load_endpoint<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn remove_endpoint(path: &Path) {
    let _ = std::fs::remove_file(path);
}

#[test]
fn sidebar_defaults_to_expanded_and_roundtrips() {
    let mut cfg: AppConfig = serde_json::from_str("{}").unwrap();
    assert!(!cfg.sidebar_collapsed);
    cfg.sidebar_collapsed = true;
    let saved = serde_json::to_value(&cfg).unwrap();
    let restored: AppConfig = serde_json::from_value(saved).unwrap();
    assert!(restored.sidebar_collapsed);
}

#[test]
fn ipc_endpoint_roundtrip() {
    // Exercise the default discovery helpers without overwriting a running daemon's token.
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp
        .path()
        .join(AppConfig::ipc_endpoint_path().file_name().unwrap());
    assert_eq!(path.file_name().unwrap(), "ipc-endpoint.json");
    let mut info = IpcEndpointInfo {
        addr: "127.0.0.1:6789".into(),
        token: "first".into(),
        pid: std::process::id(),
    };
    save_endpoint(&path, &info).unwrap();
    info.token = "second".into();
    save_endpoint(&path, &info).unwrap();
    assert_eq!(load_endpoint(&path), Some(info));
    remove_endpoint(&path);
    assert!(load_endpoint::<IpcEndpointInfo>(&path).is_none());
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
}

fn save_endpoint(path: &Path, info: &impl Serialize) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let data = serde_json::to_vec_pretty(info)?;
    let tmp = path.with_extension(format!("{:016x}.tmp", rand::random::<u64>()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp)?;
    let result = file.write_all(&data);
    drop(file);
    result
        .and_then(|()| std::fs::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(tmp);
        })
}
