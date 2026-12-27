//! Authenticated loopback NDJSON IPC between the daemon and --ui process.

mod client;
#[cfg(windows)]
pub(crate) mod launch;
mod server;

pub use client::IpcClient;
pub use server::IpcServerHandle;

use purrdl_core::{
    AppConfig, EngineSnapshot, EngineTick, HostProfile, PostCompleteAction, TaskId, TaskOptions,
};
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
    Wakeup {
        targets: Vec<String>,
        open_new_dialog: bool,
    },
    RefreshTaskUrl {
        id: TaskId,
        new_urls: Vec<String>,
    },
    ChangeUris {
        id: TaskId,
        del_uris: Vec<String>,
        add_uris: Vec<String>,
    },
    UpdateTaskOptions {
        id: TaskId,
        max_download_limit: Option<u64>,
        splits: Option<usize>,
    },
    ChangePosition {
        id: TaskId,
        pos: isize,
        how: String,
    },
    SetPostCompleteAction {
        action: PostCompleteAction,
    },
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
    Tick(Box<EngineTick>),
    RpcStatus(String),
    FocusWindow { open_new_dialog: bool },
    OpenTargets { targets: Vec<String> },
    ExitUi,
}

/// Callback hooks exposed by the daemon to the IPC server.
pub trait DaemonCallbacks: Send + Sync + 'static {
    fn rpc_status_text(&self) -> String;
    fn restart_rpc_server(&self);
    fn sync_autostart(&self, enabled: bool);
    fn wakeup_ui(&self, targets: Vec<String>, open_new_dialog: bool);
    fn sync_associations(&self, torrent: bool, magnet: bool);
    fn request_daemon_shutdown(&self);
}

#[cfg(test)]
mod tests {
    use super::*;
    use purrdl_core::EngineHandle;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct MockCallbacks {
        shutdown_called: AtomicBool,
        wakeup: Mutex<Option<(Vec<String>, bool)>>,
        associations: Mutex<Option<(bool, bool)>>,
    }

    impl DaemonCallbacks for MockCallbacks {
        fn rpc_status_text(&self) -> String {
            "RPC http://127.0.0.1:6800/jsonrpc".to_string()
        }

        fn restart_rpc_server(&self) {}

        fn sync_autostart(&self, _enabled: bool) {}

        fn wakeup_ui(&self, targets: Vec<String>, open_new_dialog: bool) {
            *self.wakeup.lock().unwrap() = Some((targets, open_new_dialog));
        }

        fn sync_associations(&self, torrent: bool, magnet: bool) {
            *self.associations.lock().unwrap() = Some((torrent, magnet));
        }

        fn request_daemon_shutdown(&self) {
            self.shutdown_called.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn incremental_tick_roundtrip() {
        let push = IpcPush::Tick(Box::new(EngineTick {
            updated_tasks: Vec::new(),
            stats: purrdl_core::GlobalStats {
                download_speed: 12345,
                ..Default::default()
            },
            effective_download_limit: 98765,
            post_complete_action: PostCompleteAction::Sleep,
        }));
        let wire = serde_json::to_value(push).unwrap();
        assert_eq!(wire["event"], "tick");
        let IpcPush::Tick(tick) = serde_json::from_value(wire).unwrap() else {
            panic!("expected tick")
        };
        let mut snap = EngineSnapshot::default();
        snap.apply_tick(*tick);
        assert_eq!(snap.stats.download_speed, 12345);
        assert_eq!(snap.effective_download_limit, 98765);
        assert_eq!(snap.post_complete_action, PostCompleteAction::Sleep);
    }

    #[test]
    fn event_stream_forwards_live_ticks_with_task_options() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let engine =
            EngineHandle::start(tmp.path().join("ticks.redb"), rt.handle().clone()).unwrap();
        let server = rt
            .block_on(IpcServerHandle::start(
                engine.clone(),
                Arc::new(MockCallbacks::default()),
            ))
            .unwrap();
        let client = IpcClient::connect(server.local_addr, server.token.clone()).unwrap();
        let events = client.subscribe_events_background();
        // A local listener deliberately leaves the metadata probe outstanding so a tick
        // is guaranteed without downloading anything or relying on an external service.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let id = client
            .add_uri(
                vec![format!(
                    "http://{}/file.bin",
                    listener.local_addr().unwrap()
                )],
                TaskOptions {
                    dir: Some(tmp.path().to_owned()),
                    no_proxy: true,
                    max_download_limit: Some(2048),
                    ..Default::default()
                },
            )
            .unwrap();
        let tick = rt.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if let IpcPush::Tick(tick) = events.recv().await.unwrap() {
                        break tick;
                    }
                }
            })
            .await
            .expect("no incremental IPC event")
        });
        assert_eq!(tick.stats.num_active, 1);
        assert_eq!(tick.updated_tasks.len(), 1);
        assert_eq!(tick.updated_tasks[0].id, id);
        assert_eq!(tick.updated_tasks[0].options.max_download_limit, Some(2048));
        server.stop();
        engine.shutdown();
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
        let callbacks = Arc::new(MockCallbacks::default());

        let server = rt
            .block_on(IpcServerHandle::start(engine.clone(), callbacks.clone()))
            .unwrap();

        // Unauthorized token must be rejected.
        assert!(IpcClient::connect(server.local_addr, "wrong-token".into()).is_err());

        let client = IpcClient::connect(server.local_addr, server.token.clone()).unwrap();
        let (boot_snap, boot_rpc) = client.bootstrap();
        assert!(boot_snap.tasks.is_empty());
        assert!(boot_rpc.contains("6800"));

        let mut cfg = boot_snap.config;
        cfg.rpc_enabled = false;
        cfg.assoc_magnet = true;
        client.update_config(cfg, true).unwrap();
        assert_eq!(*callbacks.associations.lock().unwrap(), Some((false, true)));
        let targets = vec!["magnet:?dn=猫".to_owned()];
        client.wakeup(targets.clone(), true).unwrap();
        assert_eq!(
            *callbacks.wakeup.lock().unwrap(),
            Some((targets.clone(), true))
        );

        // A second launch can arrive before the first UI subscribes.
        server.prepare_ui_launch();
        server.push_to_ui(IpcPush::OpenTargets { targets });
        let events_rx = client.subscribe_events_background();

        // Initial RPC status event arrives immediately.
        let first_ev = events_rx.recv_blocking().unwrap();
        assert!(matches!(first_ev, IpcPush::RpcStatus(_)));
        assert!(matches!(
            events_rx.recv_blocking().unwrap(),
            IpcPush::Snapshot(_)
        ));
        assert!(matches!(events_rx.recv_blocking().unwrap(),
            IpcPush::OpenTargets { targets } if targets == ["magnet:?dn=猫"]));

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
        let replacement = "https://example.com/renewed".to_string();
        client
            .refresh_task_url(&id, vec![replacement.clone()])
            .unwrap();
        client
            .change_uris(&id, vec![], vec!["https://mirror.example.org/a".into()])
            .unwrap();
        client
            .update_task_options(&id, Some(4096), Some(5))
            .unwrap();
        client
            .set_post_complete_action(PostCompleteAction::Quit)
            .unwrap();
        let changed = client.snapshot();
        assert_eq!(changed.post_complete_action, PostCompleteAction::Quit);
        assert_eq!(
            changed.tasks[0].urls,
            [replacement, "https://mirror.example.org/a".into()]
        );
        assert_eq!(changed.tasks[0].options.max_download_limit, Some(4096));
        assert_eq!(changed.tasks[0].options.splits, Some(5));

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

        assert_eq!(client.change_position(&id, 0, "end").unwrap(), 1);
        assert_eq!(client.change_position(&id, -1, "cur").unwrap(), 0);
        assert_eq!(client.change_position(&bt_id, 0, "set").unwrap(), 0);
        assert!(client.change_position(&id, 1, "invalid").is_err());

        // Server-to-UI focus control push; bound the wait if forwarding regresses.
        server.push_to_ui(IpcPush::FocusWindow {
            open_new_dialog: true,
        });
        rt.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                while !matches!(
                    events_rx.recv().await.unwrap(),
                    IpcPush::FocusWindow {
                        open_new_dialog: true
                    }
                ) {}
            })
            .await
            .unwrap();
        });

        // Shutdown request callback.
        client.shutdown_daemon().unwrap();
        assert!(callbacks.shutdown_called.load(Ordering::SeqCst));

        server.stop();
        engine.shutdown();
    }
}
