//! Headless background daemon (`purrdl.exe` without `--ui`).

use crate::autostart;
use crate::format::format_bytes;
use crate::ipc::{DaemonCallbacks, ENV_IPC_PORT, ENV_IPC_TOKEN, IpcPush, IpcServerHandle};
use crate::notify::{self, NotifyClickAction};
use crate::tray::{TrayCommand, init_tray_icon};
use purrdl_core::{AppConfig, EngineEvent, EngineHandle, RpcEndpointInfo, TaskId};
use purrdl_rpc::RpcServerHandle;
use single_instance::SingleInstance;
use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct DaemonContext {
    engine: EngineHandle,
    tokio_rt: Arc<tokio::runtime::Runtime>,
    rpc_server: Mutex<Option<RpcServerHandle>>,
    rpc_status: Mutex<String>,
    cmd_tx: async_channel::Sender<TrayCommand>,
    wake_loop: Arc<dyn Fn() + Send + Sync>,
}

impl DaemonContext {
    fn restart_rpc_server_inner(&self) {
        if let Ok(mut guard) = self.rpc_server.lock()
            && let Some(old) = guard.take()
        {
            old.stop();
        }

        let cfg = self.engine.get_config();
        if !cfg.rpc_enabled {
            RpcEndpointInfo::remove_default();
            if let Ok(mut s) = self.rpc_status.lock() {
                *s = "RPC 已关闭".to_string();
            }
            return;
        }

        let listen_addr = cfg.rpc_listen_addr.clone();
        let engine = self.engine.clone();
        let cmd_tx = self.cmd_tx.clone();
        let wake = Arc::clone(&self.wake_loop);
        let on_wakeup: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = cmd_tx.try_send(TrayCommand::ShowWindow);
            wake();
        });

        let push_engine = self.engine.clone();
        let push_cmd_tx = self.cmd_tx.clone();
        let push_wake = Arc::clone(&self.wake_loop);
        let on_push: Arc<dyn Fn(TaskId) + Send + Sync> = Arc::new(move |gid: TaskId| {
            if !push_engine.get_config().notify_on_rpc_push {
                return;
            }
            let name = push_engine
                .get_task(&gid)
                .map(|t| t.filename)
                .unwrap_or_else(|| gid.to_string());
            let (title, body) = notify::format_rpc_push_notification(&name);
            let _ = push_cmd_tx.try_send(TrayCommand::Notify {
                title,
                body,
                is_error: false,
                click_action: NotifyClickAction::ShowWindow,
            });
            push_wake();
        });

        let result = self
            .tokio_rt
            .block_on(RpcServerHandle::start_with_push_hook(
                &listen_addr,
                engine,
                Some(on_wakeup),
                Some(on_push),
            ));

        match result {
            Ok(handle) => {
                let addr = handle.local_addr;
                let endpoint = RpcEndpointInfo {
                    url: format!("http://{addr}/jsonrpc"),
                    secret: cfg.rpc_secret.clone(),
                };
                if let Err(err) = endpoint.save_default() {
                    tracing::warn!("failed to write rpc-endpoint.json: {err}");
                }
                if let Ok(mut guard) = self.rpc_server.lock() {
                    *guard = Some(handle);
                }
                if let Ok(mut s) = self.rpc_status.lock() {
                    *s = format!("RPC http://{addr}/jsonrpc");
                }
            }
            Err(err) => {
                RpcEndpointInfo::remove_default();
                tracing::error!("failed to bind Aria2 JSON-RPC on {listen_addr}: {err}");
                if let Ok(mut s) = self.rpc_status.lock() {
                    *s = format!("RPC 启动失败 ({listen_addr})");
                }
            }
        }
    }

    fn shutdown_all(&self) {
        RpcEndpointInfo::remove_default();
        if let Ok(mut guard) = self.rpc_server.lock()
            && let Some(old) = guard.take()
        {
            old.stop();
        }
        self.engine.shutdown();
    }
}

impl DaemonCallbacks for DaemonContext {
    fn rpc_status_text(&self) -> String {
        self.rpc_status
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| "RPC 未启动".to_string())
    }

    fn restart_rpc_server(&self) {
        self.restart_rpc_server_inner();
    }

    fn sync_autostart(&self, enabled: bool) {
        if let Err(err) = autostart::sync_autostart(enabled) {
            tracing::warn!(enabled, "failed to sync Windows auto-start: {err}");
        }
    }

    fn request_daemon_shutdown(&self) {
        let _ = self.cmd_tx.try_send(TrayCommand::Quit);
        (self.wake_loop)();
    }
}

pub fn run_daemon(force_minimized: bool) {
    let instance = SingleInstance::new("io.purrdl.desktop.single_instance")
        .expect("failed to initialize single-instance lock");
    if !instance.is_single() {
        notify_existing_instance();
        return;
    }
    let _single_instance_guard = instance;

    let tokio_rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(8)
            .thread_keep_alive(Duration::from_secs(10))
            .thread_name("purrdl-worker")
            .enable_all()
            .build()
            .expect("failed to create Tokio runtime"),
    );

    let db_path = AppConfig::default_db_path();
    let engine = EngineHandle::start(&db_path, tokio_rt.handle().clone())
        .expect("failed to start PurrDL download engine");

    let (cmd_tx, cmd_rx) = async_channel::bounded::<TrayCommand>(32);
    let wake_loop = make_thread_waker();

    let ctx = Arc::new(DaemonContext {
        engine: engine.clone(),
        tokio_rt: Arc::clone(&tokio_rt),
        rpc_server: Mutex::new(None),
        rpc_status: Mutex::new("RPC 启动中...".to_string()),
        cmd_tx: cmd_tx.clone(),
        wake_loop: Arc::clone(&wake_loop),
    });

    ctx.restart_rpc_server_inner();

    if engine.get_config().auto_start
        && let Err(err) = autostart::sync_autostart(true)
    {
        tracing::warn!("failed to refresh Windows auto-start entry: {err}");
    }

    let ipc_server = tokio_rt
        .block_on(IpcServerHandle::start(
            engine.clone(),
            Arc::clone(&ctx) as Arc<dyn DaemonCallbacks>,
        ))
        .expect("failed to start PurrDL local IPC server");

    tracing::info!(
        ipc_port = ipc_server.local_addr.port(),
        "PurrDL background daemon ready (headless mode)"
    );

    let _tray_icon = init_tray_icon(cmd_tx.clone(), Arc::clone(&wake_loop));
    notify::install_click_handler(cmd_tx.clone(), Arc::clone(&wake_loop));
    spawn_notification_listener(&tokio_rt, engine.clone(), cmd_tx, Arc::clone(&wake_loop));

    let mut ui_child: Option<Child> = None;
    let start_minimized = force_minimized || engine.get_config().start_minimized;
    if !start_minimized {
        ensure_ui_process(&mut ui_child, &ipc_server, false);
    }

    run_native_event_loop(&cmd_rx, |cmd| match cmd {
        TrayCommand::ShowWindow => {
            ensure_ui_process(&mut ui_child, &ipc_server, false);
            false
        }
        TrayCommand::NewDownload => {
            ensure_ui_process(&mut ui_child, &ipc_server, true);
            false
        }
        TrayCommand::PauseAll => {
            let _ = ctx.engine.pause_all();
            false
        }
        TrayCommand::ResumeAll => {
            let _ = ctx.engine.unpause_all();
            false
        }
        TrayCommand::Notify {
            title,
            body,
            is_error,
            click_action,
        } => {
            notify::show_notification(&title, &body, is_error, click_action);
            false
        }
        TrayCommand::Quit => true,
    });

    tracing::info!("PurrDL daemon shutting down...");
    ipc_server.stop();
    terminate_ui_child(&mut ui_child);
    ctx.shutdown_all();
}

fn spawn_notification_listener(
    rt: &tokio::runtime::Runtime,
    engine: EngineHandle,
    cmd_tx: async_channel::Sender<TrayCommand>,
    wake_loop: Arc<dyn Fn() + Send + Sync>,
) {
    let rx = engine.subscribe();
    rt.spawn(async move {
        while let Ok(event) = rx.recv().await {
            match event {
                EngineEvent::TaskCompleted { id, path, filename } => {
                    let cfg = engine.get_config();
                    if cfg.notify_on_complete {
                        let size_text = engine
                            .get_task(&id)
                            .and_then(|t| t.total_length)
                            .map(format_bytes)
                            .unwrap_or_default();
                        let (title, body) =
                            notify::format_complete_notification(&filename, &size_text);
                        let _ = cmd_tx.try_send(TrayCommand::Notify {
                            title,
                            body,
                            is_error: false,
                            click_action: NotifyClickAction::OpenDownloadDir { path },
                        });
                        wake_loop();
                    }
                }
                EngineEvent::TaskSkipped {
                    path,
                    filename,
                    total_length,
                    ..
                } => {
                    let cfg = engine.get_config();
                    if cfg.notify_on_complete {
                        let size_text = format_bytes(total_length);
                        let (title, body) =
                            notify::format_skipped_notification(&filename, &size_text);
                        let _ = cmd_tx.try_send(TrayCommand::Notify {
                            title,
                            body,
                            is_error: false,
                            click_action: NotifyClickAction::OpenDownloadDir { path },
                        });
                        wake_loop();
                    }
                }
                EngineEvent::TaskError { id, message } => {
                    let cfg = engine.get_config();
                    if cfg.notify_on_error {
                        let name = engine
                            .get_task(&id)
                            .map(|t| t.filename)
                            .unwrap_or_else(|| id.to_string());
                        let (title, body) = notify::format_error_notification(&name, &message);
                        let _ = cmd_tx.try_send(TrayCommand::Notify {
                            title,
                            body,
                            is_error: true,
                            click_action: NotifyClickAction::ShowWindow,
                        });
                        wake_loop();
                    }
                }
                _ => {}
            }
        }
    });
}

fn ensure_ui_process(
    ui_child: &mut Option<Child>,
    ipc_server: &IpcServerHandle,
    open_new_dialog: bool,
) {
    if let Some(child) = ui_child.as_mut() {
        match child.try_wait() {
            Ok(Some(_)) => {
                *ui_child = None;
            }
            Ok(None) => {
                if ipc_server.has_connected_ui() {
                    ipc_server.push_to_ui(IpcPush::FocusWindow { open_new_dialog });
                }
                return;
            }
            Err(_) => {
                *ui_child = None;
            }
        }
    }

    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(err) => {
            tracing::error!("cannot locate current executable to spawn UI: {err}");
            return;
        }
    };

    let mut cmd = Command::new(exe);
    cmd.arg("--ui");
    if open_new_dialog {
        cmd.arg("--new-task");
    }
    cmd.env(ENV_IPC_PORT, ipc_server.local_addr.port().to_string());
    cmd.env(ENV_IPC_TOKEN, &ipc_server.token);

    match cmd.spawn() {
        Ok(child) => {
            tracing::info!(pid = child.id(), "spawned on-demand PurrDL UI process");
            *ui_child = Some(child);
        }
        Err(err) => {
            tracing::error!("failed to spawn PurrDL UI process: {err}");
        }
    }
}

fn terminate_ui_child(ui_child: &mut Option<Child>) {
    if let Some(mut child) = ui_child.take() {
        for _ in 0..10 {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn notify_existing_instance() {
    let addr_str = RpcEndpointInfo::load_default()
        .and_then(|info| {
            info.url
                .strip_prefix("http://")
                .and_then(|rest| rest.split('/').next())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "127.0.0.1:6800".to_string());

    let Ok(addr) = addr_str.parse::<SocketAddr>() else {
        return;
    };
    if let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(400)) {
        let _ = stream.set_write_timeout(Some(Duration::from_millis(400)));
        let req = format!(
            "POST /_purrdl/wakeup HTTP/1.1\r\nHost: {addr}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let _ = stream.write_all(req.as_bytes());
        let _ = stream.flush();
    }
}

#[cfg(windows)]
const WM_APP_TRAY_WAKE: u32 = 0x8000 + 42;

#[cfg(windows)]
fn make_thread_waker() -> Arc<dyn Fn() + Send + Sync> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn PostThreadMessageW(id_thread: u32, msg: u32, wparam: usize, lparam: isize) -> i32;
    }

    let tid = unsafe { GetCurrentThreadId() };
    Arc::new(move || unsafe {
        let _ = PostThreadMessageW(tid, WM_APP_TRAY_WAKE, 0, 0);
    })
}

#[cfg(windows)]
fn run_native_event_loop(
    cmd_rx: &async_channel::Receiver<TrayCommand>,
    mut on_cmd: impl FnMut(TrayCommand) -> bool,
) {
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Default)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct Msg {
        hwnd: *mut c_void,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        pt: Point,
        lprivate: u32,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetMessageW(
            lp_msg: *mut Msg,
            hwnd: *mut c_void,
            w_msg_filter_min: u32,
            w_msg_filter_max: u32,
        ) -> i32;
        fn TranslateMessage(lp_msg: *const Msg) -> i32;
        fn DispatchMessageW(lp_msg: *const Msg) -> isize;
    }

    let mut msg = Msg {
        hwnd: std::ptr::null_mut(),
        message: 0,
        wparam: 0,
        lparam: 0,
        time: 0,
        pt: Point::default(),
        lprivate: 0,
    };

    loop {
        while let Ok(cmd) = cmd_rx.try_recv() {
            if on_cmd(cmd) {
                return;
            }
        }

        let ret = unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) };
        if ret <= 0 {
            break;
        }
        if msg.message != WM_APP_TRAY_WAKE {
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

#[cfg(not(windows))]
fn make_thread_waker() -> Arc<dyn Fn() + Send + Sync> {
    Arc::new(|| {})
}

#[cfg(not(windows))]
fn run_native_event_loop(
    cmd_rx: &async_channel::Receiver<TrayCommand>,
    mut on_cmd: impl FnMut(TrayCommand) -> bool,
) {
    while let Ok(cmd) = cmd_rx.recv_blocking() {
        if on_cmd(cmd) {
            break;
        }
    }
}
