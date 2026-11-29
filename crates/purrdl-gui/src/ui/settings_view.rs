use crate::app_state::AppServices;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme, Icon, Sizable, StyledExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use purrdl_core::{AppConfig, CloseAction, HostProfile, ThemePreference};
use std::path::PathBuf;

pub struct SettingsView {
    download_dir: Entity<InputState>,
    max_concurrent: Entity<InputState>,
    heuristic_max_splits: Entity<InputState>,
    default_splits: Entity<InputState>,
    speed_limit_kbps: Entity<InputState>,
    user_agent: Entity<InputState>,
    proxy: Entity<InputState>,
    rpc_listen_addr: Entity<InputState>,
    rpc_secret: Entity<InputState>,

    rpc_enabled: bool,
    lazy_ramp_up: bool,
    minimize_to_tray: bool,
    dark_theme: bool,
    host_profiles: Vec<HostProfile>,
    notice: Option<(String, bool)>,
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
            rpc_listen_addr,
            rpc_secret,
            rpc_enabled: cfg.rpc_enabled,
            lazy_ramp_up: cfg.lazy_ramp_up,
            minimize_to_tray: cfg.close_action == CloseAction::MinimizeToTray,
            dark_theme: cfg.theme != ThemePreference::Light,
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
                "PurrDL/0.1.0".into()
            } else {
                ua
            },
            proxy: if proxy_raw.is_empty() {
                None
            } else {
                Some(proxy_raw)
            },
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
        let muted_fg = cx.theme().muted_foreground;
        let muted = cx.theme().muted;
        let rpc_addr = self.rpc_listen_addr.read(cx).value().trim().to_string();
        let rpc_url = format!(
            "http://{}/jsonrpc",
            if rpc_addr.is_empty() {
                "127.0.0.1:6800"
            } else {
                &rpc_addr
            }
        );

        let host_count = self.host_profiles.len();
        let host_summary = if host_count == 0 {
            "尚未学习任何站点画像（启用启发式下载后自动记录）".to_string()
        } else {
            let preview: Vec<String> = self
                .host_profiles
                .iter()
                .take(3)
                .map(|p| match p.rate_limit_cap {
                    Some(cap) => format!("{} (429上限 {})", p.host, cap),
                    None => format!("{} (最优 {} 线程)", p.host, p.optimal_splits),
                })
                .collect();
            let suffix = if host_count > 3 {
                format!(" 等 {host_count} 个站点")
            } else {
                String::new()
            };
            format!(
                "已学习 {host_count} 个站点：{}{} ",
                preview.join(" · "),
                suffix
            )
        };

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
            .child(
                section_card("常规与低占用策略", cx)
                    .child(setting_field("默认下载目录", Input::new(&self.download_dir), cx))
                    .child(
                        div()
                            .h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .v_flex()
                                    .child(div().text_sm().child("关闭窗口时最小化到系统托盘"))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted_fg)
                                            .child("开启后关闭主窗口会直接销毁 GPUI 界面并释放显存，仅留后台下载引擎与 RPC 服务"),
                                    ),
                            )
                            .child(
                                Switch::new("close-to-tray-switch")
                                    .checked(self.minimize_to_tray)
                                    .on_change(cx.listener(|this, checked, _, cx| {
                                        this.minimize_to_tray = *checked;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().child("深色外观模式"))
                            .child(
                                Switch::new("dark-mode-switch")
                                    .checked(self.dark_theme)
                                    .on_change(cx.listener(|this, checked, window, cx| {
                                        this.dark_theme = *checked;
                                        AppServices::apply_theme(
                                            if *checked {
                                                ThemePreference::Dark
                                            } else {
                                                ThemePreference::Light
                                            },
                                            Some(window),
                                            cx,
                                        );
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child(
                section_card("多线程启发式下载引擎", cx)
                    .child(
                        div()
                            .h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .v_flex()
                                    .child(div().text_sm().child("默认启用启发式动态下载（推荐）"))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted_fg)
                                            .child("自动结合文件体积、实时边际吞吐与站点历史画像调优线程数；宽带饱和或触发 429 自动刹车"),
                                    ),
                            )
                            .child(
                                Switch::new("lazy-ramp-up-switch")
                                    .checked(self.lazy_ramp_up)
                                    .on_change(cx.listener(|this, checked, _, cx| {
                                        this.lazy_ramp_up = *checked;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .child(setting_field("最大同时下载任务数 (1-32)", Input::new(&self.max_concurrent), cx)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(setting_field("启发式自动上限 (2-32 线程)", Input::new(&self.heuristic_max_splits), cx)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(setting_field("手动模式默认线程数 (1-32)", Input::new(&self.default_splits), cx)),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .child(setting_field("全局限速 (KB/s，0 不限速)", Input::new(&self.speed_limit_kbps), cx)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(setting_field("默认 User-Agent", Input::new(&self.user_agent), cx)),
                            ),
                    )
                    .child(setting_field("全局代理 (留空自动跟随系统代理)", Input::new(&self.proxy), cx))
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_3()
                            .py_2()
                            .rounded(px(8.0))
                            .bg(muted.opacity(0.6))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .flex_1()
                                    .truncate()
                                    .child(host_summary),
                            )
                            .when(host_count > 0, |el| {
                                el.child(
                                    Button::new("clear-host-profiles")
                                        .ghost()
                                        .small()
                                        .icon(Icon::new(LucideIcon::Trash))
                                        .label("清空站点记忆")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            match cx.global::<AppServices>().ipc.clear_host_profiles() {
                                                Ok(n) => {
                                                    this.host_profiles.clear();
                                                    this.notice = Some((
                                                        format!("已清除 {n} 条站点启发式记忆"),
                                                        false,
                                                    ));
                                                }
                                                Err(err) => {
                                                    this.notice = Some((
                                                        format!("清除失败: {err}"),
                                                        true,
                                                    ));
                                                }
                                            }
                                            cx.notify();
                                        })),
                                )
                            }),
                    ),
            )
            .child(
                section_card("Aria2 JSON-RPC 2.0 兼容推送", cx)
                    .child(
                        div()
                            .h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .v_flex()
                                    .child(div().text_sm().child("启用 Aria2 JSON-RPC 服务"))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted_fg)
                                            .child("兼容 Aria2 Explorer、AriaNg、油猴脚本等浏览器插件的 HTTP / WebSocket 推送"),
                                    ),
                            )
                            .child(
                                Switch::new("rpc-enable-switch")
                                    .checked(self.rpc_enabled)
                                    .on_change(cx.listener(|this, checked, _, cx| {
                                        this.rpc_enabled = *checked;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .child(setting_field("监听地址", Input::new(&self.rpc_listen_addr), cx)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(setting_field("RPC Secret Token (可选)", Input::new(&self.rpc_secret), cx)),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .px_3()
                            .py_2()
                            .rounded(px(8.0))
                            .bg(muted.opacity(0.6))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child(format!("插件接口地址: {rpc_url}")),
                            )
                            .child({
                                let copy_url = rpc_url.clone();
                                Button::new("copy-rpc-url")
                                    .ghost()
                                    .small()
                                    .icon(Icon::new(LucideIcon::Copy))
                                    .label("复制地址")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy_url.clone(),
                                        ));
                                        this.notice =
                                            Some(("已复制 Aria2 JSON-RPC 地址到剪贴板".into(), false));
                                        cx.notify();
                                    }))
                            }),
                    ),
            )
            .child(
                div()
                    .h_flex()
                    .w_full()
                    .justify_end()
                    .pb_4()
                    .child(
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

fn section_card(title: &'static str, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .v_flex()
        .w_full()
        .gap_3()
        .p_4()
        .rounded(px(10.0))
        .bg(theme.secondary.opacity(0.4))
        .border_1()
        .border_color(theme.border)
        .child(
            div()
                .text_sm()
                .font_semibold()
                .text_color(theme.foreground)
                .child(title),
        )
}

fn setting_field(label: &'static str, control: impl IntoElement, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .v_flex()
        .gap_1()
        .child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(label),
        )
        .child(control)
}
