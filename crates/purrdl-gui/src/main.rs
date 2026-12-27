#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app_state;
mod assoc;
mod autostart;
pub(crate) mod cli_args;
mod daemon;
mod format;
mod ipc;
mod notify;
mod power;
mod tray;
mod ui;
#[cfg(windows)]
mod win32_window;

use crate::app_state::{AppServices, open_or_focus_main_window_with_targets};
use crate::cli_args::GuiCliArgs;
use crate::ipc::{IpcClient, IpcPush};
use gpui_kit::QuitMode;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use tracing_subscriber::EnvFilter;

// Embed only the icons used by PurrDL and its gpui-component widgets.
gpui_kit::assets::icon_assets!(
    PurrAssets,
    [
        Cat,
        Check,
        CircleAlert,
        CircleCheck,
        Clock,
        Copy,
        Download,
        ExternalLink,
        FolderOpen,
        Globe,
        List,
        Moon,
        PanelLeftClose,
        PanelLeftOpen,
        Pause,
        Play,
        Plus,
        RotateCw,
        Settings,
        Sun,
        Trash,
        TriangleAlert,
        CircleX,
        Close,
        Eye,
        EyeOff,
        Loader,
        LoaderCircle,
        WindowClose,
        WindowMaximize,
        WindowMinimize,
        WindowRestore,
    ]
);

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| {
            EnvFilter::new(
                "purrdl_core=info,purrdl_rpc=info,purrdl_gui=info,purrdl=info,gpui=warn,gpui_windows=warn",
            )
        }))
        .init();

    let args = GuiCliArgs::from_env();
    if args.is_ui_mode {
        run_ui_process(args);
    } else {
        daemon::run_daemon(args);
    }
}

fn run_ui_process(args: GuiCliArgs) {
    let ipc = match IpcClient::from_env() {
        Ok(client) => client,
        Err(err) => {
            tracing::error!("cannot start PurrDL UI without daemon IPC: {err}");
            return;
        }
    };

    let (initial_snapshot, initial_rpc_status) = ipc.bootstrap();
    let initial_theme = initial_snapshot.config.theme;
    let initial_close_action = initial_snapshot.config.close_action;
    let events_rx = ipc.subscribe_events_background();

    let services = AppServices {
        ipc,
        rpc_status: Mutex::new(initial_rpc_status),
        close_action: Mutex::new(initial_close_action),
        initial_snapshot: Mutex::new(Some(initial_snapshot)),
        is_hidden: AtomicBool::new(false),
        grace_exit_task: Mutex::new(None),
        main_window: Mutex::new(None),
    };

    gpui_kit::application()
        .with_assets(PurrAssets)
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx| {
            gpui_kit::init(cx);
            AppServices::apply_theme(initial_theme, None, cx);
            cx.set_global(services);

            open_or_focus_main_window_with_targets(cx, args.open_new_dialog, args.targets);

            cx.spawn(async move |cx| {
                while let Ok(msg) = events_rx.recv().await {
                    let should_break = cx.update(|cx| match msg {
                        IpcPush::Snapshot(snap) => {
                            let services = cx.global::<AppServices>();
                            services.set_close_action(snap.config.close_action);
                            let should_notify = !services.is_window_hidden();
                            if let Some((_, view)) = services.window() {
                                view.update(cx, |v, cx| v.apply_snapshot(*snap, should_notify, cx));
                            }
                            false
                        }
                        IpcPush::Tick(tick) => {
                            let services = cx.global::<AppServices>();
                            let is_hidden = services.is_window_hidden();
                            if let Some((_, view)) = services.window() {
                                view.update(cx, |v, cx| v.apply_tick(*tick, !is_hidden, cx));
                            }
                            false
                        }
                        IpcPush::RpcStatus(status) => {
                            let services = cx.global::<AppServices>();
                            services.set_rpc_status(status);
                            if !services.is_window_hidden()
                                && let Some((_, view)) = services.window()
                            {
                                view.update(cx, |_, cx| cx.notify());
                            }
                            false
                        }
                        IpcPush::FocusWindow { open_new_dialog } => {
                            open_or_focus_main_window_with_targets(cx, open_new_dialog, Vec::new());
                            false
                        }
                        IpcPush::OpenTargets { targets } => {
                            open_or_focus_main_window_with_targets(cx, false, targets);
                            false
                        }
                        IpcPush::ExitUi => {
                            // Tray Quit bypasses on_window_should_close. The daemon keeps
                            // the existing command connection alive while waiting for us.
                            #[cfg(windows)]
                            if !cx.global::<AppServices>().is_window_hidden() {
                                cx.global::<AppServices>().save_window_bounds();
                            }
                            cx.quit();
                            true
                        }
                    });
                    if should_break {
                        break;
                    }
                }
            })
            .detach();
        });
}
