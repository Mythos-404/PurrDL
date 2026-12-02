use crate::app_state::AppServices;
use crate::format::{format_bytes, format_speed};
use crate::ui::app_view::{NavTab, PurrAppView};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{ActiveTheme, Icon, StyledExt, TitleBar};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

impl PurrAppView {
    pub(super) fn render_title_bar(&self, cx: &App) -> impl IntoElement + use<> {
        let primary = cx.theme().primary;
        let primary_fg = cx.theme().primary_foreground;
        let fg = cx.theme().foreground;
        let muted_fg = cx.theme().muted_foreground;
        let success = cx.theme().success;
        let speed = self.snapshot.stats.download_speed;
        let active = self.snapshot.stats.num_active;
        let rpc_online = cx
            .global::<AppServices>()
            .rpc_status_text()
            .starts_with("RPC http://");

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

    pub(super) fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let sidebar_bg = cx.theme().sidebar;
        let sidebar_border = cx.theme().sidebar_border;
        let fg = cx.theme().foreground;
        let muted_fg = cx.theme().muted_foreground;
        let secondary = cx.theme().secondary;
        let border = cx.theme().border;
        let success = cx.theme().success;

        let num_active = self.snapshot.stats.num_active;
        let num_waiting = self.snapshot.stats.num_waiting;
        let num_stopped = self.snapshot.stats.num_stopped;
        let total_count = self.snapshot.tasks.len();
        let rpc_status = cx.global::<AppServices>().rpc_status_text();
        let rpc_online = rpc_status.starts_with("RPC http://");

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
            .w(px(220.0))
            .h_full()
            .bg(sidebar_bg)
            .border_r_1()
            .border_color(sidebar_border)
            .p_3()
            .justify_between()
            .child(
                div()
                    .v_flex()
                    .gap_2()
                    .child(
                        div()
                            .px_3()
                            .pt_1()
                            .text_xs()
                            .font_medium()
                            .text_color(muted_fg)
                            .child("任务视图"),
                    )
                    .child(
                        div()
                            .v_flex()
                            .gap_1()
                            .child(nav_all)
                            .child(nav_dl)
                            .child(nav_wait)
                            .child(nav_done)
                            .child(div().h(px(1.0)).my_2().bg(sidebar_border))
                            .child(nav_settings),
                    ),
            )
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .p_2()
                    .rounded(px(8.0))
                    .bg(secondary.opacity(0.45))
                    .border_1()
                    .border_color(border)
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(div().size(px(8.0)).rounded(px(99.0)).bg(if rpc_online {
                                success
                            } else {
                                muted_fg
                            }))
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(fg)
                                    .child("Aria2 JSON-RPC"),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted_fg)
                            .truncate()
                            .child(rpc_status),
                    ),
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

        div()
            .id(("nav", tab as usize))
            .h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .px_3()
            .py_2()
            .rounded(px(8.0))
            .cursor_pointer()
            .bg(if active {
                primary.opacity(0.16)
            } else {
                gpui_kit::transparent_black()
            })
            .hover(move |s| s.bg(accent.opacity(0.5)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.active_tab = tab;
                cx.notify();
            }))
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .child(Icon::new(icon).size(px(16.0)).text_color(if active {
                        primary
                    } else {
                        muted_fg
                    }))
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .text_color(if active { fg } else { muted_fg })
                            .child(label),
                    ),
            )
            .when(count > 0 && tab != NavTab::Settings, |el| {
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
    }

    pub(super) fn render_status_bar(&self, cx: &App) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let stats = &self.snapshot.stats;
        let limit = self.snapshot.config.max_overall_download_limit;

        div()
            .h_flex()
            .w_full()
            .h(px(32.0))
            .px_4()
            .items_center()
            .justify_between()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.sidebar)
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_4()
                    .child(format!("下载中: {}", stats.num_active))
                    .child(format!("等待/暂停: {}", stats.num_waiting))
                    .child(format!("已完成: {}", stats.num_stopped)),
            )
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_4()
                    .when(limit > 0, |el| {
                        el.child(format!("限速: {}/s", format_bytes(limit)))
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
                    ),
            )
    }
}
