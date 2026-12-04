use super::{
    ClientRole, DaemonCallbacks, HandshakeReply, HandshakeRequest, IpcPush, IpcReply, IpcRequest,
};
use purrdl_core::{EngineEvent, EngineHandle};
use serde::Serialize;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader as TokioBufReader};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, oneshot};

pub struct IpcServerHandle {
    pub local_addr: SocketAddr,
    pub token: String,
    ui_push_tx: broadcast::Sender<IpcPush>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl IpcServerHandle {
    pub async fn start(
        engine: EngineHandle,
        callbacks: Arc<dyn DaemonCallbacks>,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let local_addr = listener.local_addr()?;
        let token = generate_session_token();
        let (ui_push_tx, _) = broadcast::channel::<IpcPush>(64);
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

        let token_clone = token.clone();
        let push_tx_clone = ui_push_tx.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = &mut shutdown_rx => break,
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, _)) => {
                                let _ = stream.set_nodelay(true);
                                let engine = engine.clone();
                                let callbacks = Arc::clone(&callbacks);
                                let expected_token = token_clone.clone();
                                let push_tx = push_tx_clone.clone();
                                tokio::spawn(async move {
                                    handle_connection(
                                        stream,
                                        engine,
                                        callbacks,
                                        expected_token,
                                        push_tx,
                                    )
                                    .await;
                                });
                            }
                            Err(err) => {
                                tracing::warn!("PurrDL IPC accept error: {err}");
                                tokio::time::sleep(Duration::from_millis(50)).await;
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
            local_addr,
            token,
            ui_push_tx,
            shutdown_tx: Some(shutdown_tx),
        })
    }

    pub fn push_to_ui(&self, msg: IpcPush) {
        let _ = self.ui_push_tx.send(msg);
    }

    /// Returns `true` if at least one UI event stream is currently connected.
    pub fn has_connected_ui(&self) -> bool {
        self.ui_push_tx.receiver_count() > 0
    }

    pub fn stop(mut self) {
        let _ = self.ui_push_tx.send(IpcPush::ExitUi);
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

async fn handle_connection(
    stream: tokio::net::TcpStream,
    engine: EngineHandle,
    callbacks: Arc<dyn DaemonCallbacks>,
    expected_token: String,
    ui_push_tx: broadcast::Sender<IpcPush>,
) {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = TokioBufReader::new(read_half);
    let mut line = String::new();

    let n = match tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line)).await {
        Ok(Ok(n)) => n,
        _ => return,
    };
    if n == 0 {
        return;
    }

    let handshake: HandshakeRequest = match serde_json::from_str(line.trim()) {
        Ok(h) => h,
        Err(_) => {
            let _ = write_json_line_async(
                &mut write_half,
                &HandshakeReply {
                    ok: false,
                    error: Some("invalid handshake".into()),
                },
            )
            .await;
            return;
        }
    };

    if handshake.token != expected_token {
        let _ = write_json_line_async(
            &mut write_half,
            &HandshakeReply {
                ok: false,
                error: Some("unauthorized".into()),
            },
        )
        .await;
        return;
    }

    if write_json_line_async(
        &mut write_half,
        &HandshakeReply {
            ok: true,
            error: None,
        },
    )
    .await
    .is_err()
    {
        return;
    }

    match handshake.role {
        ClientRole::Command => {
            handle_command_loop(
                &mut reader,
                &mut write_half,
                &engine,
                &callbacks,
                &ui_push_tx,
            )
            .await;
        }
        ClientRole::Events => {
            handle_events_loop(&mut write_half, &engine, &callbacks, ui_push_tx.subscribe()).await;
        }
    }
}

async fn handle_command_loop(
    reader: &mut TokioBufReader<tokio::net::tcp::OwnedReadHalf>,
    write_half: &mut tokio::net::tcp::OwnedWriteHalf,
    engine: &EngineHandle,
    callbacks: &Arc<dyn DaemonCallbacks>,
    ui_push_tx: &broadcast::Sender<IpcPush>,
) {
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<IpcRequest>(trimmed) {
            Ok(req) => dispatch_ipc_request(req, engine, callbacks, ui_push_tx),
            Err(err) => IpcReply::Error(format!("invalid request: {err}")),
        };
        if write_json_line_async(write_half, &reply).await.is_err() {
            break;
        }
    }
}

fn dispatch_ipc_request(
    req: IpcRequest,
    engine: &EngineHandle,
    callbacks: &Arc<dyn DaemonCallbacks>,
    ui_push_tx: &broadcast::Sender<IpcPush>,
) -> IpcReply {
    match req {
        IpcRequest::Bootstrap => IpcReply::Bootstrap {
            snapshot: Box::new(engine.snapshot()),
            rpc_status: callbacks.rpc_status_text(),
        },
        IpcRequest::GetSnapshot => IpcReply::Snapshot(Box::new(engine.snapshot())),
        IpcRequest::GetConfig => IpcReply::Config(Box::new(engine.get_config())),
        IpcRequest::UpdateConfig {
            config,
            restart_rpc,
        } => {
            let auto_start = config.auto_start;
            let rpc_enabled = config.rpc_enabled;
            let rpc_secret = config.rpc_secret.clone();
            match engine.update_config(*config) {
                Ok(()) => {
                    callbacks.sync_autostart(auto_start);
                    if restart_rpc {
                        callbacks.restart_rpc_server();
                        let _ = ui_push_tx.send(IpcPush::RpcStatus(callbacks.rpc_status_text()));
                    } else if rpc_enabled
                        && let Some(mut info) = purrdl_core::RpcEndpointInfo::load_default()
                    {
                        info.secret = rpc_secret;
                        let _ = info.save_default();
                    }
                    IpcReply::Ok
                }
                Err(e) => IpcReply::Error(e.to_string()),
            }
        }
        IpcRequest::AddUri { urls, options } => match engine.add_uri(urls, *options) {
            Ok(id) => IpcReply::TaskId(id),
            Err(e) => IpcReply::Error(e.to_string()),
        },
        IpcRequest::AddTorrent {
            torrent_base64,
            options,
        } => {
            use base64::Engine as _;
            match base64::engine::general_purpose::STANDARD.decode(torrent_base64.trim()) {
                Ok(bytes) => match engine.add_torrent(bytes, *options) {
                    Ok(id) => IpcReply::TaskId(id),
                    Err(e) => IpcReply::Error(e.to_string()),
                },
                Err(e) => IpcReply::Error(format!("invalid base64 torrent: {e}")),
            }
        }
        IpcRequest::Pause { id } => match engine.pause(&id) {
            Ok(()) => IpcReply::Ok,
            Err(e) => IpcReply::Error(e.to_string()),
        },
        IpcRequest::Unpause { id } => match engine.unpause(&id) {
            Ok(()) => IpcReply::Ok,
            Err(e) => IpcReply::Error(e.to_string()),
        },
        IpcRequest::Remove { id, delete_files } => match engine.remove(&id, delete_files) {
            Ok(()) => IpcReply::Ok,
            Err(e) => IpcReply::Error(e.to_string()),
        },
        IpcRequest::PauseAll => match engine.pause_all() {
            Ok(()) => IpcReply::Ok,
            Err(e) => IpcReply::Error(e.to_string()),
        },
        IpcRequest::UnpauseAll => match engine.unpause_all() {
            Ok(()) => IpcReply::Ok,
            Err(e) => IpcReply::Error(e.to_string()),
        },
        IpcRequest::PurgeStopped => match engine.purge_stopped() {
            Ok(n) => IpcReply::Count(n),
            Err(e) => IpcReply::Error(e.to_string()),
        },
        IpcRequest::ListHostProfiles => IpcReply::HostProfiles(engine.list_host_profiles()),
        IpcRequest::ClearHostProfiles => match engine.clear_host_profiles() {
            Ok(n) => IpcReply::Count(n),
            Err(e) => IpcReply::Error(e.to_string()),
        },
        IpcRequest::ShutdownDaemon => {
            callbacks.request_daemon_shutdown();
            IpcReply::Ok
        }
    }
}

async fn handle_events_loop(
    write_half: &mut tokio::net::tcp::OwnedWriteHalf,
    engine: &EngineHandle,
    callbacks: &Arc<dyn DaemonCallbacks>,
    mut control_rx: broadcast::Receiver<IpcPush>,
) {
    let engine_rx = engine.subscribe();

    // Send initial RPC status immediately so the UI does not have to poll it.
    let init_status = IpcPush::RpcStatus(callbacks.rpc_status_text());
    if write_json_line_async(write_half, &init_status)
        .await
        .is_err()
    {
        return;
    }

    loop {
        tokio::select! {
            ev = engine_rx.recv() => {
                match ev {
                    Ok(EngineEvent::Snapshot(snap)) => {
                        if write_json_line_async(write_half, &IpcPush::Snapshot(Box::new(snap))).await.is_err() {
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            ctrl = control_rx.recv() => {
                match ctrl {
                    Ok(msg) => {
                        let is_exit = matches!(msg, IpcPush::ExitUi);
                        if write_json_line_async(write_half, &msg).await.is_err() || is_exit {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}

async fn write_json_line_async<T: Serialize>(
    write_half: &mut tokio::net::tcp::OwnedWriteHalf,
    value: &T,
) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    bytes.push(b'\n');
    write_half.write_all(&bytes).await?;
    write_half.flush().await
}

fn generate_session_token() -> String {
    let bytes: [u8; 16] = rand::random();
    let mut out = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}
