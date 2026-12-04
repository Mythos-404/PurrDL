use crate::app_state::AppServices;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::InputState;
use gpui_kit::component::{ActiveTheme, Icon, StyledExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use purrdl_core::{
    AppConfig, CloseAction, DEFAULT_USER_AGENT, FileConflictPolicy, HostProfile, ThemePreference,
};
use std::path::PathBuf;

pub struct SettingsView {
    pub(super) download_dir: Entity<InputState>,
    pub(super) max_concurrent: Entity<InputState>,
    pub(super) heuristic_max_splits: Entity<InputState>,
    pub(super) default_splits: Entity<InputState>,
    pub(super) speed_limit_kbps: Entity<InputState>,
    pub(super) user_agent: Entity<InputState>,
    pub(super) proxy: Entity<InputState>,
    pub(super) bt_listen_port: Entity<InputState>,
    pub(super) bt_upload_limit_kbps: Entity<InputState>,
    pub(super) rpc_listen_addr: Entity<InputState>,
    pub(super) rpc_secret: Entity<InputState>,

    pub(super) rpc_enabled: bool,
    pub(super) lazy_ramp_up: bool,
    pub(super) minimize_to_tray: bool,
    pub(super) dark_theme: bool,
    pub(super) auto_start: bool,
    pub(super) notify_on_complete: bool,
    pub(super) notify_on_error: bool,
    pub(super) notify_on_rpc_push: bool,
    pub(super) bt_enabled: bool,
    pub(super) bt_enable_dht: bool,
    pub(super) bt_seed_after_complete: bool,
    pub(super) file_conflict_policy: FileConflictPolicy,
    pub(super) host_profiles: Vec<HostProfile>,
    pub(super) notice: Option<(String, bool)>,
}

impl SettingsView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let ipc = cx.global::<AppServices>().ipc.clone();
        let cfg = ipc.get_config();
        let host_profiles = ipc.list_host_profiles();

        let download_dir = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(cfg.download_dir.to_string_lossy().to_string())
        });
        let max_concurrent = cx.new(|cx| {
            InputState::new(window, cx).default_value(cfg.max_concurrent_downloads.to_string())
        });
        let heuristic_max_splits = cx.new(|cx| {
            InputState::new(window, cx).default_value(cfg.heuristic_max_splits.to_string())
        });
        let default_splits =
            cx.new(|cx| InputState::new(window, cx).default_value(cfg.default_splits.to_string()));
        let speed_limit_kbps = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value((cfg.max_overall_download_limit / 1024).to_string())
                .placeholder("0 = 不限速")
        });
        let user_agent =
            cx.new(|cx| InputState::new(window, cx).default_value(cfg.user_agent.clone()));
        let proxy = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(cfg.proxy.clone().unwrap_or_default())
                .placeholder("留空自动跟随系统代理，或手动填 http://127.0.0.1:7890")
        });
        let bt_listen_port = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(cfg.bt_listen_port.to_string())
                .placeholder("0 = 自动分配")
        });
        let bt_upload_limit_kbps = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value((cfg.bt_max_upload_limit / 1024).to_string())
                .placeholder("0 = 不限速")
        });
        let rpc_listen_addr =
            cx.new(|cx| InputState::new(window, cx).default_value(cfg.rpc_listen_addr.clone()));
        let rpc_secret = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(cfg.rpc_secret.clone())
                .placeholder("留空表示无需 token 鉴权")
        });

        Self {
            download_dir,
            max_concurrent,
            heuristic_max_splits,
            default_splits,
            speed_limit_kbps,
            user_agent,
            proxy,
            bt_listen_port,
            bt_upload_limit_kbps,
            rpc_listen_addr,
            rpc_secret,
            rpc_enabled: cfg.rpc_enabled,
            lazy_ramp_up: cfg.lazy_ramp_up,
            minimize_to_tray: cfg.close_action == CloseAction::MinimizeToTray,
            dark_theme: cfg.theme != ThemePreference::Light,
            auto_start: cfg.auto_start,
            notify_on_complete: cfg.notify_on_complete,
            notify_on_error: cfg.notify_on_error,
            notify_on_rpc_push: cfg.notify_on_rpc_push,
            bt_enabled: cfg.bt_enabled,
            bt_enable_dht: cfg.bt_enable_dht,
            bt_seed_after_complete: cfg.bt_seed_after_complete,
            file_conflict_policy: cfg.file_conflict_policy,
            host_profiles,
            notice: None,
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prev = cx.global::<AppServices>().ipc.get_config();

        let dir_str = self.download_dir.read(cx).value().trim().to_string();
        let max_conc = self
            .max_concurrent
            .read(cx)
            .value()
            .trim()
            .parse::<usize>()
            .unwrap_or(prev.max_concurrent_downloads)
            .clamp(1, 32);
        let heuristic_max = self
            .heuristic_max_splits
            .read(cx)
            .value()
            .trim()
            .parse::<usize>()
            .unwrap_or(prev.heuristic_max_splits)
            .clamp(2, 32);
        let splits = self
            .default_splits
            .read(cx)
            .value()
            .trim()
            .parse::<usize>()
            .unwrap_or(prev.default_splits)
            .clamp(1, 32);
        let speed_kbps = self
            .speed_limit_kbps
            .read(cx)
            .value()
            .trim()
            .parse::<u64>()
            .unwrap_or(0);
        let ua = self.user_agent.read(cx).value().trim().to_string();
        let proxy_raw = self.proxy.read(cx).value().trim().to_string();
        let bt_port = self
            .bt_listen_port
            .read(cx)
            .value()
            .trim()
            .parse::<u16>()
            .unwrap_or(prev.bt_listen_port);
        let bt_up_kbps = self
            .bt_upload_limit_kbps
            .read(cx)
            .value()
            .trim()
            .parse::<u64>()
            .unwrap_or(0);
        let rpc_addr = self.rpc_listen_addr.read(cx).value().trim().to_string();
        let rpc_secret = self.rpc_secret.read(cx).value().trim().to_string();

        let next = AppConfig {
            download_dir: if dir_str.is_empty() {
                prev.download_dir.clone()
            } else {
                PathBuf::from(dir_str)
            },
            max_concurrent_downloads: max_conc,
            default_splits: splits,
            lazy_ramp_up: self.lazy_ramp_up,
            heuristic_max_splits: heuristic_max,
            max_overall_download_limit: speed_kbps.saturating_mul(1024),
            max_task_download_limit: prev.max_task_download_limit,
            rpc_enabled: self.rpc_enabled,
            rpc_listen_addr: if rpc_addr.is_empty() {
                "127.0.0.1:6800".into()
            } else {
                rpc_addr
            },
            rpc_secret,
            close_action: if self.minimize_to_tray {
                CloseAction::MinimizeToTray
            } else {
                CloseAction::Quit
            },
            start_minimized: prev.start_minimized,
            theme: if self.dark_theme {
                ThemePreference::Dark
            } else {
                ThemePreference::Light
            },
            user_agent: if ua.is_empty() {
                DEFAULT_USER_AGENT.into()
            } else {
                ua
            },
            proxy: if proxy_raw.is_empty() {
                None
            } else {
                Some(proxy_raw)
            },
            notify_on_complete: self.notify_on_complete,
            notify_on_error: self.notify_on_error,
            notify_on_rpc_push: self.notify_on_rpc_push,
            auto_start: self.auto_start,
            bt_enabled: self.bt_enabled,
            bt_enable_dht: self.bt_enable_dht,
            bt_listen_port: bt_port,
            bt_seed_after_complete: self.bt_seed_after_complete,
            bt_max_upload_limit: bt_up_kbps.saturating_mul(1024),
            file_conflict_policy: self.file_conflict_policy,
        };

        let rpc_changed =
            next.rpc_enabled != prev.rpc_enabled || next.rpc_listen_addr != prev.rpc_listen_addr;
        let theme_pref = next.theme;

        let res = cx
            .global::<AppServices>()
            .ipc
            .update_config(next, rpc_changed);
        match res {
            Ok(()) => {
                AppServices::apply_theme(theme_pref, Some(window), cx);
                self.notice = Some(("配置已保存并立即生效".into(), false));
            }
            Err(err) => {
                self.notice = Some((format!("保存失败: {err}"), true));
            }
        }
        cx.notify();
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let danger = cx.theme().danger;
        let success = cx.theme().success;

        div()
            .id("settings-scroll")
            .v_flex()
            .size_full()
            .overflow_y_scroll()
            .p_5()
            .gap_5()
            .when_some(self.notice.clone(), |el, (msg, is_err)| {
                let color = if is_err { danger } else { success };
                el.child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .rounded(px(8.0))
                        .bg(color.opacity(0.14))
                        .text_sm()
                        .text_color(color)
                        .child(Icon::new(if is_err {
                            LucideIcon::CircleAlert
                        } else {
                            LucideIcon::CircleCheck
                        }))
                        .child(msg),
                )
            })
            .child(self.render_general_section(cx))
            .child(self.render_engine_section(cx))
            .child(self.render_bt_section(cx))
            .child(self.render_rpc_section(cx))
            .child(
                div().h_flex().w_full().justify_end().pb_4().child(
                    Button::new("save-settings")
                        .primary()
                        .icon(Icon::new(LucideIcon::Check))
                        .label("保存并应用设置")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.save(window, cx);
                        })),
                ),
            )
    }
}
