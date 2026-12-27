use super::{
    ClientRole, ENV_IPC_PORT, ENV_IPC_TOKEN, HandshakeReply, HandshakeRequest, IpcPush, IpcReply,
    IpcRequest,
};
use purrdl_core::{
    AppConfig, EngineSnapshot, HostProfile, PostCompleteAction, TaskId, TaskOptions,
};
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct SyncConn {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
}

impl SyncConn {
    fn connect(addr: SocketAddr, token: &str, role: ClientRole) -> std::io::Result<Self> {
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))?;
        let _ = stream.set_nodelay(true);
        if matches!(role, ClientRole::Command) {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
        }

        let mut writer = stream.try_clone()?;
        let mut reader = BufReader::new(stream);

        let handshake = HandshakeRequest {
            token: token.to_string(),
            role,
        };
        let mut payload = serde_json::to_vec(&handshake)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        payload.push(b'\n');
        writer.write_all(&payload)?;
        writer.flush()?;

        let mut reply_line = String::new();
        let n = reader.read_line(&mut reply_line)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "IPC handshake closed",
            ));
        }
        let reply: HandshakeReply = serde_json::from_str(reply_line.trim())
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        if !reply.ok {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                reply.error.unwrap_or_else(|| "handshake rejected".into()),
            ));
        }

        Ok(Self { reader, writer })
    }

    fn call(&mut self, req: &IpcRequest) -> std::io::Result<IpcReply> {
        let mut payload = serde_json::to_vec(req)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        payload.push(b'\n');
        self.writer.write_all(&payload)?;
        self.writer.flush()?;

        let mut line = String::new();
        let n = self.reader.read_line(&mut line)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "IPC command connection closed",
            ));
        }
        serde_json::from_str(line.trim())
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }
}

#[derive(Clone)]
pub struct IpcClient {
    addr: SocketAddr,
    token: String,
    conn: Arc<Mutex<Option<SyncConn>>>,
}

impl IpcClient {
    pub fn from_env() -> Result<Self, String> {
        let port_str = std::env::var(ENV_IPC_PORT)
            .map_err(|_| format!("missing environment variable {ENV_IPC_PORT}"))?;
        let port: u16 = port_str
            .trim()
            .parse()
            .map_err(|e| format!("invalid {ENV_IPC_PORT}: {e}"))?;
        let token = std::env::var(ENV_IPC_TOKEN)
            .map_err(|_| format!("missing environment variable {ENV_IPC_TOKEN}"))?;
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        Self::connect(addr, token)
    }

    pub fn connect(addr: SocketAddr, token: String) -> Result<Self, String> {
        let conn = SyncConn::connect(addr, &token, ClientRole::Command)
            .map_err(|e| format!("failed to connect to PurrDL daemon at {addr}: {e}"))?;
        Ok(Self {
            addr,
            token,
            conn: Arc::new(Mutex::new(Some(conn))),
        })
    }

    pub fn subscribe_events_background(&self) -> async_channel::Receiver<IpcPush> {
        let addr = self.addr;
        let token = self.token.clone();
        let (tx, rx) = async_channel::bounded::<IpcPush>(64);

        let _ = std::thread::Builder::new()
            .name("purrdl-ipc-events".into())
            .spawn(move || {
                let mut conn = match SyncConn::connect(addr, &token, ClientRole::Events) {
                    Ok(c) => c,
                    Err(err) => {
                        tracing::error!("failed to subscribe to PurrDL daemon events: {err}");
                        let _ = tx.send_blocking(IpcPush::ExitUi);
                        return;
                    }
                };
                let mut line = String::new();
                loop {
                    line.clear();
                    match conn.reader.read_line(&mut line) {
                        Ok(0) | Err(_) => {
                            let _ = tx.send_blocking(IpcPush::ExitUi);
                            break;
                        }
                        Ok(_) => {
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            if let Ok(msg) = serde_json::from_str::<IpcPush>(trimmed) {
                                let is_exit = matches!(msg, IpcPush::ExitUi);
                                if tx.send_blocking(msg).is_err() || is_exit {
                                    break;
                                }
                            }
                        }
                    }
                }
            });

        rx
    }

    pub fn bootstrap(&self) -> (EngineSnapshot, String) {
        match self.send(IpcRequest::Bootstrap) {
            Ok(IpcReply::Bootstrap {
                snapshot,
                rpc_status,
            }) => (*snapshot, rpc_status),
            _ => (EngineSnapshot::default(), "RPC 未连接".to_string()),
        }
    }

    fn send(&self, req: IpcRequest) -> Result<IpcReply, String> {
        let mut guard = self
            .conn
            .lock()
            .map_err(|_| "IPC mutex poisoned".to_string())?;
        // Try existing connection first; transparently reconnect once on transient EOF.
        for attempt in 0..2 {
            if guard.is_none() {
                let fresh = SyncConn::connect(self.addr, &self.token, ClientRole::Command)
                    .map_err(|e| format!("IPC reconnect failed: {e}"))?;
                *guard = Some(fresh);
            }
            if let Some(ref mut conn) = *guard {
                match conn.call(&req) {
                    Ok(reply) => return Ok(reply),
                    Err(err) if attempt == 0 => {
                        tracing::debug!("IPC command retry after disconnect: {err}");
                        *guard = None;
                        continue;
                    }
                    Err(err) => {
                        *guard = None;
                        return Err(format!("IPC call failed: {err}"));
                    }
                }
            }
        }
        Err("IPC call failed".into())
    }

    pub fn snapshot(&self) -> EngineSnapshot {
        match self.send(IpcRequest::GetSnapshot) {
            Ok(IpcReply::Snapshot(s)) => *s,
            _ => EngineSnapshot::default(),
        }
    }

    pub fn get_config(&self) -> AppConfig {
        self.try_get_config().unwrap_or_default()
    }

    pub fn try_get_config(&self) -> Result<AppConfig, String> {
        match self.send(IpcRequest::GetConfig)? {
            IpcReply::Config(c) => Ok(*c),
            IpcReply::Error(e) => Err(e),
            _ => Err("unexpected IPC reply".into()),
        }
    }

    fn command(&self, request: IpcRequest) -> Result<(), String> {
        match self.send(request)? {
            IpcReply::Ok => Ok(()),
            IpcReply::Error(e) => Err(e),
            _ => Err("unexpected IPC reply".into()),
        }
    }

    pub fn wakeup(&self, targets: Vec<String>, open_new_dialog: bool) -> Result<(), String> {
        self.command(IpcRequest::Wakeup {
            targets,
            open_new_dialog,
        })
    }

    pub fn refresh_task_url(&self, id: &TaskId, new_urls: Vec<String>) -> Result<(), String> {
        self.command(IpcRequest::RefreshTaskUrl {
            id: id.clone(),
            new_urls,
        })
    }

    pub fn change_uris(
        &self,
        id: &TaskId,
        del_uris: Vec<String>,
        add_uris: Vec<String>,
    ) -> Result<(), String> {
        self.command(IpcRequest::ChangeUris {
            id: id.clone(),
            del_uris,
            add_uris,
        })
    }

    pub fn update_task_options(
        &self,
        id: &TaskId,
        max_download_limit: Option<u64>,
        splits: Option<usize>,
    ) -> Result<(), String> {
        self.command(IpcRequest::UpdateTaskOptions {
            id: id.clone(),
            max_download_limit,
            splits,
        })
    }

    pub fn change_position(&self, id: &TaskId, pos: isize, how: &str) -> Result<usize, String> {
        match self.send(IpcRequest::ChangePosition {
            id: id.clone(),
            pos,
            how: how.into(),
        })? {
            IpcReply::Count(n) => Ok(n),
            IpcReply::Error(e) => Err(e),
            _ => Err("unexpected IPC reply".into()),
        }
    }

    pub fn set_post_complete_action(&self, action: PostCompleteAction) -> Result<(), String> {
        self.command(IpcRequest::SetPostCompleteAction { action })
    }

    pub fn update_config(&self, config: AppConfig, restart_rpc: bool) -> Result<(), String> {
        self.command(IpcRequest::UpdateConfig {
            config: Box::new(config),
            restart_rpc,
        })
    }

    pub fn add_uri(&self, urls: Vec<String>, options: TaskOptions) -> Result<TaskId, String> {
        match self.send(IpcRequest::AddUri {
            urls,
            options: Box::new(options),
        })? {
            IpcReply::TaskId(id) => Ok(id),
            IpcReply::Error(e) => Err(e),
            _ => Err("unexpected IPC reply".into()),
        }
    }

    pub fn add_torrent(
        &self,
        torrent_bytes: &[u8],
        options: TaskOptions,
    ) -> Result<TaskId, String> {
        use base64::Engine as _;
        let torrent_base64 = base64::engine::general_purpose::STANDARD.encode(torrent_bytes);
        match self.send(IpcRequest::AddTorrent {
            torrent_base64,
            options: Box::new(options),
        })? {
            IpcReply::TaskId(id) => Ok(id),
            IpcReply::Error(e) => Err(e),
            _ => Err("unexpected IPC reply".into()),
        }
    }

    pub fn pause(&self, id: &TaskId) -> Result<(), String> {
        self.command(IpcRequest::Pause { id: id.clone() })
    }

    pub fn unpause(&self, id: &TaskId) -> Result<(), String> {
        self.command(IpcRequest::Unpause { id: id.clone() })
    }

    pub fn remove(&self, id: &TaskId, delete_files: bool) -> Result<(), String> {
        self.command(IpcRequest::Remove {
            id: id.clone(),
            delete_files,
        })
    }

    pub fn pause_all(&self) -> Result<(), String> {
        self.command(IpcRequest::PauseAll)
    }

    pub fn unpause_all(&self) -> Result<(), String> {
        self.command(IpcRequest::UnpauseAll)
    }

    pub fn purge_stopped(&self) -> Result<usize, String> {
        match self.send(IpcRequest::PurgeStopped)? {
            IpcReply::Count(n) => Ok(n),
            IpcReply::Error(e) => Err(e),
            _ => Err("unexpected IPC reply".into()),
        }
    }

    pub fn list_host_profiles(&self) -> Vec<HostProfile> {
        match self.send(IpcRequest::ListHostProfiles) {
            Ok(IpcReply::HostProfiles(v)) => v,
            _ => Vec::new(),
        }
    }

    pub fn clear_host_profiles(&self) -> Result<usize, String> {
        match self.send(IpcRequest::ClearHostProfiles)? {
            IpcReply::Count(n) => Ok(n),
            IpcReply::Error(e) => Err(e),
            _ => Err("unexpected IPC reply".into()),
        }
    }

    pub fn shutdown_daemon(&self) -> Result<(), String> {
        self.command(IpcRequest::ShutdownDaemon)
    }
}
