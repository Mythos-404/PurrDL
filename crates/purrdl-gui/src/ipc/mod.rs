//! Authenticated loopback NDJSON IPC between the daemon and --ui process.

mod client;
mod server;

pub use client::IpcClient;
pub use server::IpcServerHandle;

use purrdl_core::{AppConfig, EngineSnapshot, HostProfile, TaskId, TaskOptions};
use serde::{Deserialize, Serialize};

pub const ENV_IPC_PORT: &str = "PURRDL_IPC_PORT";
pub const ENV_IPC_TOKEN: &str = "PURRDL_IPC_TOKEN";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ClientRole {
    Command,
    Events,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct HandshakeRequest {
    pub(super) token: String,
    pub(super) role: ClientRole,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct HandshakeReply {
    pub(super) ok: bool,
    #[serde(default)]
    pub(super) error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum IpcRequest {
    Bootstrap,
    GetSnapshot,
    GetConfig,
    UpdateConfig {
        config: Box<AppConfig>,
        restart_rpc: bool,
    },
    AddUri {
        urls: Vec<String>,
        options: Box<TaskOptions>,
    },
    AddTorrent {
        torrent_base64: String,
        options: Box<TaskOptions>,
    },
    Pause {
        id: TaskId,
    },
    Unpause {
        id: TaskId,
    },
    Remove {
        id: TaskId,
        delete_files: bool,
    },
    PauseAll,
    UnpauseAll,
    PurgeStopped,
    ListHostProfiles,
    ClearHostProfiles,
    ShutdownDaemon,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum IpcReply {
    Ok,
    Bootstrap {
        snapshot: Box<EngineSnapshot>,
        rpc_status: String,
    },
    Snapshot(Box<EngineSnapshot>),
    Config(Box<AppConfig>),
    TaskId(TaskId),
    Count(usize),
    HostProfiles(Vec<HostProfile>),
    Error(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", content = "data", rename_all = "snake_case")]
pub enum IpcPush {
    Snapshot(Box<EngineSnapshot>),
    RpcStatus(String),
    FocusWindow { open_new_dialog: bool },
    ExitUi,
}

/// Callback hooks exposed by the daemon to the IPC server.
pub trait DaemonCallbacks: Send + Sync + 'static {
    fn rpc_status_text(&self) -> String;
    fn restart_rpc_server(&self);
    fn sync_autostart(&self, enabled: bool);
    fn request_daemon_shutdown(&self);
}

#[cfg(test)]
mod tests {
    use super::*;
    use purrdl_core::EngineHandle;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct MockCallbacks {
        shutdown_called: AtomicBool,
    }

    impl DaemonCallbacks for MockCallbacks {
        fn rpc_status_text(&self) -> String {
            "RPC http://127.0.0.1:6800/jsonrpc".to_string()
        }

        fn restart_rpc_server(&self) {}

        fn sync_autostart(&self, _enabled: bool) {}

        fn request_daemon_shutdown(&self) {
            self.shutdown_called.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn ipc_roundtrip_auth_and_events() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let engine =
            EngineHandle::start(tmp.path().join("test.redb"), rt.handle().clone()).unwrap();
        let callbacks = Arc::new(MockCallbacks {
            shutdown_called: AtomicBool::new(false),
        });

        let server = rt
            .block_on(IpcServerHandle::start(engine.clone(), callbacks.clone()))
            .unwrap();

        // Unauthorized token must be rejected.
        assert!(IpcClient::connect(server.local_addr, "wrong-token".into()).is_err());

        let client = IpcClient::connect(server.local_addr, server.token.clone()).unwrap();
        let (boot_snap, boot_rpc) = client.bootstrap();
        assert!(boot_snap.tasks.is_empty());
        assert!(boot_rpc.contains("6800"));

        let events_rx = client.subscribe_events_background();

        // Initial RPC status event arrives immediately.
        let first_ev = events_rx.recv_blocking().unwrap();
        assert!(matches!(first_ev, IpcPush::RpcStatus(_)));

        // Command roundtrip: add paused task & verify snapshot.
        let opts = TaskOptions {
            pause_on_add: true,
            ..Default::default()
        };
        let id = client
            .add_uri(vec!["https://example.com/file.bin".into()], opts)
            .unwrap();
        let snap = client.snapshot();
        assert_eq!(snap.tasks.len(), 1);
        assert_eq!(snap.tasks[0].id, id);

        // Command roundtrip: add paused .torrent task & verify snapshot.
        let mut torrent = Vec::new();
        torrent.extend_from_slice(
            b"d4:infod6:lengthi2048e4:name9:movie.mkv12:piece lengthi16384e6:pieces20:",
        );
        torrent.extend_from_slice(&[0x22; 20]);
        torrent.extend_from_slice(b"ee");
        let bt_id = client
            .add_torrent(
                &torrent,
                TaskOptions {
                    pause_on_add: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let snap2 = client.snapshot();
        assert!(
            snap2
                .tasks
                .iter()
                .any(|t| t.id == bt_id && t.filename == "movie.mkv")
        );

        // Server-to-UI focus control push.
        server.push_to_ui(IpcPush::FocusWindow {
            open_new_dialog: true,
        });
        let mut got_focus = false;
        for _ in 0..8 {
            if let Ok(IpcPush::FocusWindow {
                open_new_dialog: true,
            }) = events_rx.recv_blocking()
            {
                got_focus = true;
                break;
            }
        }
        assert!(got_focus, "expected FocusWindow push event");

        // Shutdown request callback.
        client.shutdown_daemon().unwrap();
        assert!(callbacks.shutdown_called.load(Ordering::SeqCst));

        server.stop();
        engine.shutdown();
    }
}
