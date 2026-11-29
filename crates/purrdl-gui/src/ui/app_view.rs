use crate::app_state::AppServices;
use crate::ui::new_task_dialog::open_new_task_dialog;
use crate::ui::settings_view::SettingsView;
use crate::ui::task_card::render_task_card;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, Icon, Sizable, StyledExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use purrdl_core::{EngineSnapshot, TaskSnapshot, TaskStatus, ThemePreference};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavTab {
    Downloading,
    Waiting,
    Completed,
    All,
    Settings,
}

pub struct PurrAppView {
    pub(super) active_tab: NavTab,
    pub(super) snapshot: EngineSnapshot,
    settings_view: Option<Entity<SettingsView>>,
    first_render_logged: bool,
}

impl PurrAppView {
    pub fn new(
        initial_snapshot: EngineSnapshot,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Self {
        Self {
            active_tab: NavTab::All,
            snapshot: initial_snapshot,
            settings_view: None,
            first_render_logged: false,
        }
    }

    pub fn apply_snapshot(
        &mut self,
        snap: EngineSnapshot,
        should_notify: bool,
        cx: &mut Context<Self>,
    ) {
        self.snapshot = snap;
        if should_notify {
            cx.notify();
        }
    }

    pub fn open_new_task_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        open_new_task_dialog(window, cx);
    }

    fn filtered_tasks(&self) -> Vec<&TaskSnapshot> {
        self.snapshot
            .tasks
            .iter()
            .filter(|t| match self.active_tab {
                NavTab::Downloading => t.status == TaskStatus::Active,
                NavTab::Waiting => matches!(t.status, TaskStatus::Waiting | TaskStatus::Paused),
                NavTab::Completed => t.status.is_stopped(),
                NavTab::All | NavTab::Settings => true,
            })
            .collect()
    }

    fn toggle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ipc = cx.global::<AppServices>().ipc.clone();
        let mut cfg = ipc.get_config();
        cfg.theme = match cfg.theme {
            ThemePreference::Light => ThemePreference::Dark,
            ThemePreference::Dark | ThemePreference::System => ThemePreference::Light,
        };
        let next = cfg.theme;
        let _ = ipc.update_config(cfg, false);
        AppServices::apply_theme(next, Some(window), cx);
        cx.notify();
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let border = cx.theme().border;
        let fg = cx.theme().foreground;
        let title = match self.active_tab {
            NavTab::All => "全部任务",
            NavTab::Downloading => "下载中",
            NavTab::Waiting => "等待与暂停",
            NavTab::Completed => "已完成与历史",
            NavTab::Settings => "偏好设置",
        };
        let is_light = self.snapshot.config.theme == ThemePreference::Light;

        div()
            .h_flex()
            .w_full()
            .h(px(56.0))
            .px_5()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(border)
            .child(div().text_lg().font_semibold().text_color(fg).child(title))
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("toolbar-new-task")
                            .primary()
                            .small()
                            .icon(Icon::new(LucideIcon::Plus))
                            .label("新建下载")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_new_task_dialog(window, cx);
                            })),
                    )
                    .when(self.active_tab != NavTab::Settings, |el| {
                        el.child(
                            Button::new("toolbar-resume-all")
                                .ghost()
                                .small()
                                .icon(Icon::new(LucideIcon::Play))
                                .tooltip("全部继续")
                                .on_click(|_, _, cx| {
                                    let _ = cx.global::<AppServices>().ipc.unpause_all();
                                }),
                        )
                        .child(
                            Button::new("toolbar-pause-all")
                                .ghost()
                                .small()
                                .icon(Icon::new(LucideIcon::Pause))
                                .tooltip("全部暂停")
                                .on_click(|_, _, cx| {
                                    let _ = cx.global::<AppServices>().ipc.pause_all();
                                }),
                        )
                        .child(
                            Button::new("toolbar-purge")
                                .ghost()
                                .small()
                                .icon(Icon::new(LucideIcon::Trash))
                                .tooltip("清理已完成记录")
                                .on_click(|_, _, cx| {
                                    let _ = cx.global::<AppServices>().ipc.purge_stopped();
                                }),
                        )
                    })
                    .child(
                        Button::new("toolbar-theme-toggle")
                            .ghost()
                            .small()
                            .icon(Icon::new(if is_light {
                                LucideIcon::Moon
                            } else {
                                LucideIcon::Sun
                            }))
                            .tooltip("切换明暗主题")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_theme(window, cx);
                            })),
                    ),
            )
    }

    fn render_task_list(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let primary = cx.theme().primary;
        let fg = cx.theme().foreground;
        let muted_fg = cx.theme().muted_foreground;
        let tasks = self.filtered_tasks();

        if tasks.is_empty() {
            return div()
                .v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .p_8()
                .child(
                    div()
                        .size(px(56.0))
                        .rounded(px(16.0))
                        .bg(primary.opacity(0.12))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(LucideIcon::Cat)
                                .size(px(28.0))
                                .text_color(primary),
                        ),
                )
                .child(
                    div()
                        .text_base()
                        .font_semibold()
                        .text_color(fg)
                        .child("暂无下载任务，猫猫正在安静待机～"),
                )
                .child(div().text_xs().text_color(muted_fg).child(format!(
                    "点击右上角「新建下载」，或将 Aria2 浏览器插件指向 http://{}/jsonrpc",
                    self.snapshot.config.rpc_listen_addr
                )))
                .child(
                    Button::new("empty-add-btn")
                        .primary()
                        .icon(Icon::new(LucideIcon::Plus))
                        .label("添加第一个下载")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_new_task_dialog(window, cx);
                        })),
                )
                .into_any_element();
        }

        let mut list = div()
            .id("task-list-scroll")
            .v_flex()
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .gap_3();

        for task in tasks {
            list = list.child(render_task_card(task, cx));
        }

        list.into_any_element()
    }
}

impl Render for PurrAppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.first_render_logged {
            self.first_render_logged = true;
            tracing::info!("PurrAppView rendered first frame");
        }
        let bg = cx.theme().background;
        let fg = cx.theme().foreground;
        let title_bar = self.render_title_bar(cx);
        let sidebar = self.render_sidebar(cx);
        let header = self.render_header(cx);
        let content = if self.active_tab == NavTab::Settings {
            let view = self
                .settings_view
                .get_or_insert_with(|| cx.new(|cx| SettingsView::new(window, cx)))
                .clone();
            view.into_any_element()
        } else {
            self.settings_view = None;
            self.render_task_list(cx).into_any_element()
        };
        let status_bar = self.render_status_bar(cx);

        div()
            .v_flex()
            .size_full()
            .bg(bg)
            .text_color(fg)
            .child(title_bar)
            .child(
                div()
                    .h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(sidebar)
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .h_full()
                            .min_w_0()
                            .child(header)
                            .child(div().flex_1().min_h_0().w_full().child(content))
                            .child(status_bar),
                    ),
            )
    }
}
