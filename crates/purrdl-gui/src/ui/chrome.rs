use crate::app_state::AppServices;
use crate::format::format_speed;
use crate::ui::app_view::{NavTab, PurrAppView};
use chrono::Timelike;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme, Icon, Sizable, StyledExt, Theme, TitleBar, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use purrdl_core::PostCompleteAction;
use std::time::Duration;

#[derive(Debug, PartialEq, Eq)]
enum RpcTone {
    Online,
    Offline,
    Error,
}

pub(super) struct RpcStatusDisplay<'a> {
    full_url: Option<&'a str>,
    short_endpoint: &'a str,
    badge: &'static str,
    tone: RpcTone,
}

impl RpcStatusDisplay<'_> {
    fn rail_tooltip(&self) -> String {
        match self.full_url {
            Some(url) => format!("Aria2 RPC {} · {url}（点击复制地址）", self.badge),
            None => format!("Aria2 RPC {}", self.badge),
        }
    }
}

pub(super) fn parse_rpc_status_display(raw: &str) -> RpcStatusDisplay<'_> {
    let raw = raw.trim();
    let status = raw.strip_prefix("RPC ").unwrap_or(raw).trim_start();
    if let Some(short_endpoint) = status.strip_prefix("http://") {
        return RpcStatusDisplay {
            full_url: Some(status),
            short_endpoint,
            badge: "在线",
            tone: RpcTone::Online,
        };
    }

    let (short_endpoint, badge, tone) = if status.contains("已关闭") {
        ("浏览器接管已关闭", "已关闭", RpcTone::Offline)
    } else if status.contains("失败") || status.contains("错误") {
        ("端口绑定失败，请检查设置", "异常", RpcTone::Error)
    } else {
        (status, "启动中", RpcTone::Offline)
    };
    RpcStatusDisplay {
        full_url: None,
        short_endpoint,
        badge,
        tone,
    }
}

fn rail_item(
    id: impl Into<ElementId>,
    icon: Icon,
    tooltip: String,
    dot: Option<Hsla>,
) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .h_flex()
        .justify_center()
        .size(px(38.0))
        .rounded(px(8.0))
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .child(icon.size(px(18.0)))
        .when_some(dot, |el, color| {
            el.child(
                div()
                    .absolute()
                    .top(px(6.0))
                    .right(px(6.0))
                    .size(px(6.0))
                    .rounded_full()
                    .bg(color),
            )
        })
}

fn rpc_copy_button(copied: bool, theme: &Theme) -> Stateful<Div> {
    let accent = theme.accent;
    let (icon, color, tooltip) = if copied {
        (LucideIcon::Check, theme.success, "已复制")
    } else {
        (LucideIcon::Copy, theme.muted_foreground, "复制 RPC 地址")
    };
    div()
        .id("sidebar-copy-rpc")
        .role(Role::Button)
        .aria_label("复制 RPC 地址")
        .tab_index(0)
        .size(px(24.0))
        .flex_shrink_0()
        .rounded(px(6.0))
        .h_flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(accent))
        .focus_visible(move |s| s.bg(accent))
        .tooltip(move |window, cx| Tooltip::new(tooltip).build(window, cx))
        .child(Icon::new(icon).size(px(13.0)).text_color(color))
}

impl PurrAppView {
    pub(super) fn render_title_bar(
        &self,
        rpc: &RpcStatusDisplay<'_>,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let primary = cx.theme().primary;
        let primary_fg = cx.theme().primary_foreground;
        let fg = cx.theme().foreground;
        let muted_fg = cx.theme().muted_foreground;
        let success = cx.theme().success;
        let speed = self.snapshot.stats.download_speed;
        let active = self.snapshot.stats.num_active;
        let rpc_online = rpc.tone == RpcTone::Online;

        TitleBar::new().child(
            div()
                .h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .pr_2()
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .size(px(20.0))
                                .rounded(px(6.0))
                                .bg(primary)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    Icon::new(LucideIcon::Cat)
                                        .size(px(12.0))
                                        .text_color(primary_fg),
                                ),
                        )
                        .child(div().text_xs().font_bold().text_color(fg).child("PurrDL"))
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted_fg)
                                .child("轻量多线程下载器"),
                        ),
                )
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_3()
                        .when(active > 0, |el| {
                            el.child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_1()
                                    .px_2()
                                    .py(px(2.0))
                                    .rounded(px(99.0))
                                    .bg(primary.opacity(0.14))
                                    .text_xs()
                                    .font_medium()
                                    .text_color(primary)
                                    .child(format!("↓ {}", format_speed(speed))),
                            )
                        })
                        .when(active == 0 && rpc_online, |el| {
                            el.child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_1()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child(div().size(px(6.0)).rounded(px(99.0)).bg(success))
                                    .child("待机中"),
                            )
                        }),
                ),
        )
    }

    pub(super) fn render_sidebar(
        &self,
        rpc: &RpcStatusDisplay<'_>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let collapsed = self.snapshot.config.sidebar_collapsed;
        let sidebar_bg = cx.theme().sidebar;
        let sidebar_border = cx.theme().sidebar_border;
        let muted_fg = cx.theme().muted_foreground;
        let (toggle_icon, toggle_tip) = if collapsed {
            (LucideIcon::PanelLeftOpen, "展开侧边栏 (Ctrl+B)")
        } else {
            (LucideIcon::PanelLeftClose, "收起侧边栏 (Ctrl+B)")
        };
        let header = div()
            .h_flex()
            .w_full()
            .when_else(
                collapsed,
                |row| row.justify_center(),
                |row| {
                    row.justify_between().px_2().pt_0p5().child(
                        div()
                            .text_xs()
                            .font_medium()
                            .text_color(muted_fg)
                            .child("任务视图"),
                    )
                },
            )
            .child(
                Button::new("toggle-sidebar")
                    .ghost()
                    .small()
                    .cursor_pointer()
                    .icon(Icon::new(toggle_icon))
                    .tooltip(toggle_tip)
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_sidebar(window, cx))),
            );

        let num_active = self.snapshot.stats.num_active;
        let num_waiting = self.snapshot.stats.num_waiting;
        let num_stopped = self.snapshot.stats.num_stopped;
        let total_count = self.snapshot.tasks.len();

        let nav_all = self.nav_item(NavTab::All, "全部任务", LucideIcon::List, total_count, cx);
        let nav_dl = self.nav_item(
            NavTab::Downloading,
            "下载中",
            LucideIcon::Download,
            num_active,
            cx,
        );
        let nav_wait = self.nav_item(
            NavTab::Waiting,
            "等待 / 暂停",
            LucideIcon::Clock,
            num_waiting,
            cx,
        );
        let nav_done = self.nav_item(
            NavTab::Completed,
            "已完成 / 历史",
            LucideIcon::CircleCheck,
            num_stopped,
            cx,
        );
        let nav_settings = self.nav_item(NavTab::Settings, "偏好设置", LucideIcon::Settings, 0, cx);

        div()
            .v_flex()
            .w(px(if collapsed { 58.0 } else { 216.0 }))
            .flex_shrink_0()
            .h_full()
            .bg(sidebar_bg)
            .border_r_1()
            .border_color(sidebar_border)
            .py_3()
            .when_else(collapsed, |el| el.px_2().items_center(), |el| el.px_3())
            .justify_between()
            .child(
                div().v_flex().w_full().gap_2().child(header).child(
                    div()
                        .v_flex()
                        .gap_1()
                        .when(collapsed, |el| el.items_center())
                        .child(nav_all)
                        .child(nav_dl)
                        .child(nav_wait)
                        .child(nav_done),
                ),
            )
            .child(
                div()
                    .v_flex()
                    .w_full()
                    .gap_2()
                    .when(collapsed, |el| el.items_center())
                    .child(div().w_full().h(px(1.0)).bg(sidebar_border))
                    .child(nav_settings)
                    .child(self.render_rpc_widget(rpc, cx)),
            )
    }

    fn show_rpc_copied(&mut self, cx: &mut Context<Self>) {
        // Zero means idle. Only the latest click's timer may clear the checkmark.
        self.rpc_copied_seq += 1;
        let seq = self.rpc_copied_seq;
        cx.notify();
        cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1500))
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this.rpc_copied_seq == seq {
                    this.rpc_copied_seq = 0;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn render_rpc_widget(
        &self,
        rpc: &RpcStatusDisplay<'_>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let muted_fg = theme.muted_foreground;
        let accent = theme.accent;
        let tone_color = match rpc.tone {
            RpcTone::Online => theme.success,
            RpcTone::Offline => muted_fg,
            RpcTone::Error => theme.danger,
        };
        let copy_address = rpc.full_url.map(|url| {
            let url = url.to_owned();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                window.push_notification(Notification::success("已复制 Aria2 JSON-RPC 地址"), cx);
            }
        });

        if self.snapshot.config.sidebar_collapsed {
            let rail = rail_item(
                "sidebar-rpc-rail",
                Icon::new(LucideIcon::Globe).text_color(muted_fg),
                rpc.rail_tooltip(),
                Some(tone_color),
            );
            return match copy_address {
                Some(copy) => rail
                    .cursor_pointer()
                    .hover(move |s| s.bg(accent.opacity(0.5)))
                    .on_click(copy),
                None => rail.cursor_default(),
            };
        }

        let indicator = div()
            .size(px(12.0))
            .flex_shrink_0()
            .rounded_full()
            .bg(tone_color.opacity(0.18))
            .h_flex()
            .justify_center()
            .child(div().size(px(6.0)).rounded_full().bg(tone_color));
        let badge = div()
            .px_1p5()
            .py(px(1.0))
            .rounded(px(99.0))
            .bg(tone_color.opacity(0.14))
            .text_color(tone_color)
            .text_size(px(10.0))
            .child(rpc.badge);
        let status = div()
            .h_flex()
            .min_w_0()
            .gap_1p5()
            .whitespace_nowrap()
            .child(indicator)
            .child(
                div()
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.foreground)
                    .child("Aria2 RPC"),
            )
            .child(badge);

        div()
            .id("sidebar-rpc-card")
            .v_flex()
            .w_full()
            .gap_1()
            .px(px(10.0))
            .py_2()
            .rounded(px(8.0))
            .bg(theme.secondary.opacity(0.35))
            .border_1()
            .border_color(theme.border.opacity(0.8))
            .cursor_default()
            .child(
                div()
                    .h_flex()
                    .w_full()
                    .justify_between()
                    .gap_1()
                    .child(status)
                    .when_some(copy_address, |row, copy| {
                        row.child(rpc_copy_button(self.rpc_copied_seq != 0, theme).on_click(
                            cx.listener(move |this, event, window, cx| {
                                copy(event, window, cx);
                                this.show_rpc_copied(cx);
                            }),
                        ))
                    }),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(muted_fg)
                    .truncate()
                    .child(rpc.short_endpoint.to_owned()),
            )
    }

    fn nav_item(
        &self,
        tab: NavTab,
        label: &'static str,
        icon: LucideIcon,
        count: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let primary = cx.theme().primary;
        let accent = cx.theme().accent;
        let fg = cx.theme().foreground;
        let muted_fg = cx.theme().muted_foreground;
        let muted = cx.theme().muted;
        let active = self.active_tab == tab;
        let has_count = count > 0 && tab != NavTab::Settings;
        let id = ("nav", tab as usize);
        let icon = Icon::new(icon).text_color(if active { primary } else { muted_fg });
        let item = if self.snapshot.config.sidebar_collapsed {
            let tooltip = if has_count {
                format!("{label} ({count})")
            } else {
                label.to_owned()
            };
            let dot = has_count.then_some(if active || tab == NavTab::Downloading {
                primary
            } else {
                muted_fg
            });
            rail_item(id, icon, tooltip, dot)
        } else {
            div()
                .id(id)
                .h_flex()
                .w_full()
                .justify_between()
                .px_3()
                .py_2()
                .rounded(px(8.0))
                .child(
                    div().h_flex().gap_2().child(icon.size(px(16.0))).child(
                        div()
                            .text_sm()
                            .font_medium()
                            .text_color(if active { fg } else { muted_fg })
                            .child(label),
                    ),
                )
                .when(has_count, |el| {
                    el.child(
                        div()
                            .px_2()
                            .py(px(1.0))
                            .rounded(px(99.0))
                            .bg(if active { primary.opacity(0.25) } else { muted })
                            .text_xs()
                            .text_color(if active { primary } else { muted_fg })
                            .child(count.to_string()),
                    )
                })
        };
        item.cursor_pointer()
            .hover(move |s| s.bg(accent.opacity(0.5)))
            .when(active, |el| el.bg(primary.opacity(0.16)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.active_tab = tab;
                cx.notify();
            }))
    }

    pub(super) fn render_status_bar(&self, cx: &App) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let stats = &self.snapshot.stats;
        let cfg = &self.snapshot.config;
        let mut limit = self.snapshot.effective_download_limit;
        let scheduled = cfg.schedule_limit_enabled && {
            let now = chrono::Local::now();
            let minute = (now.hour() * 60 + now.minute()) as u16;
            // The engine has no idle ticks. On a warm reopen the previous effective
            // limit may still refer to yesterday's schedule.
            if stats.num_active == 0 {
                limit = cfg.effective_download_limit_at(minute);
            }
            let (start, end) = (cfg.schedule_start_minute, cfg.schedule_end_minute);
            limit == cfg.schedule_download_limit
                && if start < end {
                    (start..end).contains(&minute)
                } else {
                    minute >= start || minute < end
                }
        };
        let limit_text = if limit == 0 {
            "不限速".to_string()
        } else {
            format_speed(limit)
        };
        let (action, next) = match self.snapshot.post_complete_action {
            PostCompleteAction::None => ("无操作", PostCompleteAction::Quit),
            PostCompleteAction::Quit => ("退出", PostCompleteAction::Sleep),
            PostCompleteAction::Sleep => ("睡眠", PostCompleteAction::Shutdown),
            PostCompleteAction::Shutdown => ("关机", PostCompleteAction::None),
        };

        div()
            .h_flex()
            .w_full()
            .h(px(38.0))
            .flex_shrink_0()
            .gap_2()
            .px_3()
            .items_center()
            .justify_between()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.sidebar)
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(div().flex_1().min_w_0().truncate().child(format!(
                "下载中: {}  等待/暂停: {}  已完成: {}",
                stats.num_active, stats.num_waiting, stats.num_stopped
            )))
            .child(
                div()
                    .h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_2()
                    .child(if scheduled {
                        div()
                            .px_2()
                            .py_1()
                            .rounded(px(99.0))
                            .bg(theme.warning.opacity(0.12))
                            .text_color(theme.warning)
                            .child(format!("计划限速中: {limit_text}"))
                    } else {
                        div().child(format!("限速: {limit_text}"))
                    })
                    .when(stats.upload_speed > 0, |el| {
                        el.child(
                            div()
                                .font_semibold()
                                .text_color(theme.success)
                                .child(format!("↑ {}", format_speed(stats.upload_speed))),
                        )
                    })
                    .child(
                        div()
                            .font_semibold()
                            .text_color(if stats.download_speed > 0 {
                                theme.primary
                            } else {
                                theme.muted_foreground
                            })
                            .child(format!("↓ {}", format_speed(stats.download_speed))),
                    )
                    .child(
                        Button::new("cycle-post-action")
                            .small()
                            .ghost()
                            .rounded(px(99.0))
                            .label(format!("完成后: {action}"))
                            .tooltip("全部完成后执行一次 · 点击切换：无操作 / 退出 / 睡眠 / 关机")
                            .when(
                                self.snapshot.post_complete_action != PostCompleteAction::None,
                                |b| b.primary(),
                            )
                            .on_click(move |_, window, cx| {
                                if let Err(err) = cx
                                    .global::<AppServices>()
                                    .ipc
                                    .set_post_complete_action(next)
                                {
                                    window.push_notification(Notification::error(err), cx);
                                }
                            }),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{RpcTone, parse_rpc_status_display, rpc_copy_button};
    use gpui_kit::component::Theme;
    use gpui_kit::{CursorStyle, Styled};

    #[test]
    fn rpc_copy_button_keeps_a_pointer_during_confirmation() {
        let theme = Theme::default();
        for copied in [false, true] {
            let mut button = rpc_copy_button(copied, &theme);
            assert_eq!(button.style().mouse_cursor, Some(CursorStyle::PointingHand));
        }
    }

    #[test]
    fn online_rpc_keeps_the_full_copy_url_and_shortens_only_the_display() {
        let url = "http://127.0.0.1:6800/jsonrpc";
        for raw in ["RPC http://127.0.0.1:6800/jsonrpc", url] {
            let rpc = parse_rpc_status_display(raw);
            assert_eq!(rpc.short_endpoint, "127.0.0.1:6800/jsonrpc");
            assert_eq!(rpc.full_url, Some(url));
            assert_eq!(
                rpc.rail_tooltip(),
                format!("Aria2 RPC 在线 · {url}（点击复制地址）")
            );
            assert_eq!(rpc.badge, "在线");
            assert_eq!(rpc.tone, RpcTone::Online);
        }
    }

    #[test]
    fn disabled_rpc_has_no_copy_target() {
        let rpc = parse_rpc_status_display("RPC 已关闭");
        assert_eq!(rpc.full_url, None);
        assert_eq!(rpc.short_endpoint, "浏览器接管已关闭");
        assert_eq!(rpc.rail_tooltip(), "Aria2 RPC 已关闭");
        assert_eq!(rpc.badge, "已关闭");
        assert_eq!(rpc.tone, RpcTone::Offline);
    }

    #[test]
    fn rpc_errors_suggest_checking_settings_without_promising_a_click() {
        for raw in ["RPC 启动失败 (127.0.0.1:6800)", "RPC 绑定错误"] {
            let rpc = parse_rpc_status_display(raw);
            assert_eq!(rpc.full_url, None);
            assert_eq!(rpc.short_endpoint, "端口绑定失败，请检查设置");
            assert_eq!(rpc.rail_tooltip(), "Aria2 RPC 异常");
            assert_eq!(rpc.badge, "异常");
            assert_eq!(rpc.tone, RpcTone::Error);
        }
    }

    #[test]
    fn pending_rpc_strips_whitespace_and_the_rpc_prefix() {
        let rpc = parse_rpc_status_display("  RPC 未连接  ");
        assert_eq!(rpc.full_url, None);
        assert_eq!(rpc.short_endpoint, "未连接");
        assert_eq!(rpc.rail_tooltip(), "Aria2 RPC 启动中");
        assert_eq!(rpc.badge, "启动中");
        assert_eq!(rpc.tone, RpcTone::Offline);
    }
}
