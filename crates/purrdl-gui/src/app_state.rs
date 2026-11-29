use crate::ipc::IpcClient;
use crate::ui::PurrAppView;
#[cfg(windows)]
use crate::win32_window::{bring_purrdl_window_to_front, hide_purrdl_window};
use gpui_kit::component::{Theme, ThemeMode, TitleBar};
use gpui_kit::{
    AnyWindowHandle, App, AppContext, Bounds, Entity, Global, Task, WindowBounds, px, size,
};
use purrdl_core::{CloseAction, EngineSnapshot, ThemePreference};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const DEFAULT_UI_HIDE_GRACE_SECS: u64 = 30;
const ENV_UI_GRACE_SECS: &str = "PURRDL_UI_GRACE_SECS";

fn ui_hide_grace_period() -> Duration {
    let secs = std::env::var(ENV_UI_GRACE_SECS)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_UI_HIDE_GRACE_SECS);
    Duration::from_secs(secs)
}

pub struct AppServices {
    pub ipc: IpcClient,
    pub rpc_status: Mutex<String>,
    pub close_action: Mutex<CloseAction>,
    pub initial_snapshot: Mutex<Option<EngineSnapshot>>,
    pub is_hidden: AtomicBool,
    pub grace_exit_task: Mutex<Option<Task<()>>>,
    pub main_window: Mutex<Option<(AnyWindowHandle, Entity<PurrAppView>)>>,
}

impl Global for AppServices {}

impl AppServices {
    pub fn apply_theme(pref: ThemePreference, window: Option<&mut gpui_kit::Window>, cx: &mut App) {
        let mode = match pref {
            ThemePreference::Dark | ThemePreference::System => ThemeMode::Dark,
            ThemePreference::Light => ThemeMode::Light,
        };
        Theme::change(mode, window, cx);
    }

    pub fn rpc_status_text(&self) -> String {
        self.rpc_status
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| "RPC 未启动".to_string())
    }

    pub fn set_rpc_status(&self, status: String) {
        if let Ok(mut s) = self.rpc_status.lock() {
            *s = status;
        }
    }

    pub fn close_action(&self) -> CloseAction {
        self.close_action
            .lock()
            .map(|a| *a)
            .unwrap_or(CloseAction::MinimizeToTray)
    }

    pub fn set_close_action(&self, action: CloseAction) {
        if let Ok(mut a) = self.close_action.lock() {
            *a = action;
        }
    }

    pub fn is_window_hidden(&self) -> bool {
        self.is_hidden.load(Ordering::Relaxed)
    }

    pub fn cancel_grace_exit(&self) {
        self.is_hidden.store(false, Ordering::Relaxed);
        if let Ok(mut guard) = self.grace_exit_task.lock() {
            *guard = None;
        }
    }
}

pub fn open_or_focus_main_window(cx: &mut App, open_new_dialog: bool) {
    let existing = {
        let services = cx.global::<AppServices>();
        services.cancel_grace_exit();
        services.main_window.lock().ok().and_then(|g| g.clone())
    };

    if let Some((handle, view)) = existing {
        let activated = handle.update(cx, |_, window, cx| {
            #[cfg(windows)]
            bring_purrdl_window_to_front();
            window.activate_window();
            view.update(cx, |v, cx| {
                if open_new_dialog {
                    v.open_new_task_dialog(window, cx);
                }
                cx.notify();
            });
        });
        if activated.is_ok() {
            cx.activate(true);
            tracing::info!("PurrDL main window restored from warm hide");
            return;
        }
        if let Ok(mut guard) = cx.global::<AppServices>().main_window.lock() {
            *guard = None;
        }
    }

    let bounds = Bounds::centered(None, size(px(1080.0), px(700.0)), cx);
    let mut options = TitleBar::window_options();
    options.window_bounds = Some(WindowBounds::Windowed(bounds));
    options.window_min_size = Some(size(px(820.0), px(540.0)));
    options.focus = true;
    options.show = true;
    if let Some(ref mut tb) = options.titlebar {
        tb.title = Some("PurrDL".into());
    }

    let initial_snapshot = cx
        .global::<AppServices>()
        .initial_snapshot
        .lock()
        .ok()
        .and_then(|mut g| g.take())
        .unwrap_or_else(|| cx.global::<AppServices>().ipc.snapshot());
    let theme_pref = initial_snapshot.config.theme;

    match gpui_kit::open_window(options, cx, |window, cx| {
        AppServices::apply_theme(theme_pref, Some(window), cx);

        window.on_window_should_close(cx, |_window, cx| {
            let close_action = cx.global::<AppServices>().close_action();
            if close_action == CloseAction::Quit {
                if let Ok(mut guard) = cx.global::<AppServices>().main_window.lock() {
                    *guard = None;
                }
                let _ = cx.global::<AppServices>().ipc.shutdown_daemon();
                cx.quit();
                return true;
            }

            // Hide during the warm-reopen grace period, then exit `--ui` to release GPU/GPUI RAM.
            #[cfg(windows)]
            {
                let grace = ui_hide_grace_period();
                if !grace.is_zero() && hide_purrdl_window() {
                    cx.global::<AppServices>()
                        .is_hidden
                        .store(true, Ordering::Relaxed);
                    let timer_task = cx.spawn(async move |cx| {
                        cx.background_executor().timer(grace).await;
                        cx.update(|cx| {
                            if cx.global::<AppServices>().is_window_hidden() {
                                tracing::info!(
                                    grace_secs = grace.as_secs(),
                                    "UI hide grace period elapsed; exiting UI process to reclaim RAM"
                                );
                                cx.quit();
                            }
                        });
                    });
                    if let Ok(mut guard) = cx.global::<AppServices>().grace_exit_task.lock() {
                        *guard = Some(timer_task);
                    }
                    return false;
                }
            }

            if let Ok(mut guard) = cx.global::<AppServices>().main_window.lock() {
                *guard = None;
            }
            cx.quit();
            true
        });

        let view = cx.new(|cx| PurrAppView::new(initial_snapshot, window, cx));
        if open_new_dialog {
            view.update(cx, |v, cx| v.open_new_task_dialog(window, cx));
        }
        window.activate_window();
        view
    }) {
        Ok((handle, view)) => {
            if let Ok(mut guard) = cx.global::<AppServices>().main_window.lock() {
                *guard = Some((handle, view));
            }
            let _ = handle.update(cx, |_, window, _| window.activate_window());
            #[cfg(windows)]
            bring_purrdl_window_to_front();
            cx.activate(true);
            tracing::info!("PurrDL main window opened");
        }
        Err(err) => {
            tracing::error!("failed to open PurrDL main window: {err}");
        }
    }
}
