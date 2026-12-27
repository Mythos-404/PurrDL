use crate::app_state::AppServices;
use crate::ui::chrome::parse_rpc_status_display;
use crate::ui::new_task_dialog::{
    clipboard_targets, open_new_task_dialog, open_new_task_dialog_with_targets, read_torrent,
};
use crate::ui::settings_view::SettingsView;
use crate::ui::task_card::render_task_card;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme, Icon, Sizable, StyledExt, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use purrdl_core::{EngineSnapshot, EngineTick, TaskSnapshot, TaskStatus, ThemePreference};
use std::cell::OnceCell;
use std::cmp::Reverse;
use std::rc::Rc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavTab {
    Downloading,
    Waiting,
    Completed,
    All,
    Settings,
}

impl NavTab {
    fn includes(self, task: &TaskSnapshot) -> bool {
        match self {
            Self::Downloading => task.status == TaskStatus::Active,
            Self::Waiting => matches!(task.status, TaskStatus::Waiting | TaskStatus::Paused),
            Self::Completed => task.status.is_stopped(),
            Self::All => true,
            Self::Settings => false,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum TaskSortMode {
    #[default]
    Newest,
    Speed,
    Size,
    Progress,
    Name,
}

impl TaskSortMode {
    const OPTIONS: [(Self, &'static str, &'static str); 5] = [
        (Self::Newest, "最新", "最新添加"),
        (Self::Speed, "速度", "下载速度"),
        (Self::Size, "大小", "文件大小"),
        (Self::Progress, "进度", "下载进度"),
        (Self::Name, "名称", "文件名"),
    ];
}

fn filter_and_sort_tasks(
    tasks: &[TaskSnapshot],
    tab: NavTab,
    search: &str,
    sort: TaskSortMode,
) -> Vec<usize> {
    let query = search.trim().to_lowercase();
    let matches = |text: &str| text.to_lowercase().contains(&query);
    let mut rows: Vec<_> = (0..tasks.len())
        .filter(|&i| tab.includes(&tasks[i]))
        .filter(|&i| {
            let task = &tasks[i];
            query.is_empty()
                || matches(&task.filename)
                || task.urls.first().is_some_and(|url| matches(url))
                || task.bt.as_ref().is_some_and(|bt| matches(&bt.info_hash))
        })
        .collect();

    // Cache indices only: ticking one task must not clone the history, headers or BT file lists.
    match sort {
        TaskSortMode::Newest => rows.sort_by_key(|&i| Reverse(tasks[i].created_at_ms)),
        TaskSortMode::Speed => {
            rows.sort_by_key(|&i| Reverse((tasks[i].download_speed, tasks[i].created_at_ms)))
        }
        TaskSortMode::Size => rows
            .sort_by_key(|&i| Reverse(tasks[i].total_length.unwrap_or(tasks[i].completed_length))),
        TaskSortMode::Progress => {
            rows.sort_by_key(|&i| Reverse((tasks[i].progress * 1000.0) as i32))
        }
        TaskSortMode::Name => rows.sort_by_cached_key(|&i| tasks[i].filename.to_lowercase()),
    }
    rows
}

fn add_dropped_torrents(paths: &ExternalPaths, window: &mut Window, cx: &mut App) {
    let torrents: Vec<_> = paths
        .paths()
        .iter()
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("torrent"))
        })
        .cloned()
        .collect();
    if torrents.is_empty() || window.has_active_dialog(cx) {
        return;
    }

    let ipc = cx.global::<AppServices>().ipc.clone();
    window
        .spawn(cx, async move |cx| {
            for path in torrents {
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let ipc = ipc.clone();
                let result = cx
                    .background_spawn(async move {
                        let bytes = read_torrent(&path)?;
                        ipc.add_torrent(&bytes, Default::default())
                    })
                    .await;
                let _ = cx.update(|window, cx| {
                    let note = match result {
                        Ok(_) => Notification::success(format!("已添加种子：{name}")),
                        Err(err) => Notification::error(format!("添加种子 {name} 失败：{err}")),
                    };
                    window.push_notification(note, cx);
                });
            }
        })
        .detach();
}

pub struct PurrAppView {
    pub(super) active_tab: NavTab,
    pub(super) snapshot: EngineSnapshot,
    pub(super) rpc_copied_seq: usize,
    focus_handle: FocusHandle,
    search_input: Entity<InputState>,
    sort_mode: TaskSortMode,
    list_scroll: UniformListScrollHandle,
    list_tab: NavTab,
    filtered_rows: OnceCell<Rc<Vec<usize>>>,
    settings_view: Option<Entity<SettingsView>>,
    first_render_logged: bool,
}

impl PurrAppView {
    pub fn new(
        initial_snapshot: EngineSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        // A focused task button can disappear when a row leaves the viewport.
        cx.on_focus_lost(window, |this, window, cx| {
            if !window.has_active_dialog(cx) {
                this.focus_handle.focus(window, cx);
            }
        })
        .detach();
        cx.observe_window_appearance(window, |this, window, cx| {
            let pref = this
                .settings_view
                .as_ref()
                .map_or(this.snapshot.config.theme, |v| v.read(cx).theme);
            if pref == ThemePreference::System {
                AppServices::apply_theme(pref, Some(window), cx);
            }
        })
        .detach();
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("搜索文件名或链接 (Ctrl+F)..."));
        cx.subscribe(&search_input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.reset_list();
                cx.notify();
            }
        })
        .detach();

        Self {
            active_tab: NavTab::All,
            snapshot: initial_snapshot,
            rpc_copied_seq: 0,
            focus_handle,
            search_input,
            sort_mode: TaskSortMode::default(),
            list_scroll: UniformListScrollHandle::new(),
            list_tab: NavTab::All,
            filtered_rows: OnceCell::new(),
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
        self.filtered_rows.take();
        self.refresh(should_notify, cx);
    }

    pub fn apply_tick(&mut self, tick: EngineTick, should_notify: bool, cx: &mut Context<Self>) {
        self.snapshot.apply_tick(tick);
        // Structure is unchanged. Only dynamic sort keys can reorder the visible rows.
        if !matches!(self.sort_mode, TaskSortMode::Newest | TaskSortMode::Name) {
            self.filtered_rows.take();
        }
        self.refresh(should_notify, cx);
    }

    fn refresh(&self, visible: bool, cx: &mut Context<Self>) {
        if visible {
            #[cfg(windows)]
            self.sync_taskbar();
            cx.notify();
        }
    }

    #[cfg(windows)]
    pub fn sync_taskbar(&self) {
        let (state, completed, total) = taskbar_progress(&self.snapshot);
        crate::win32_window::set_taskbar_progress(state, completed, total);
    }

    pub fn open_new_task_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        open_new_task_dialog(window, cx);
    }

    fn filtered_tasks(&self, cx: &App) -> Vec<usize> {
        filter_and_sort_tasks(
            &self.snapshot.tasks,
            self.active_tab,
            &self.search_input.read(cx).value(),
            self.sort_mode,
        )
    }

    fn reset_list(&mut self) {
        self.filtered_rows.take();
        self.list_scroll
            .scroll_to_item_strict(0, ScrollStrategy::Top);
    }

    fn clear_search(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_input
            .update(cx, |input, cx| input.clean(window, cx));
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.is_held || window.has_active_dialog(cx) {
            return;
        }
        let key = &event.keystroke;
        match key.key.as_str() {
            "b" if key.modifiers == Modifiers::control() => self.toggle_sidebar(window, cx),
            "n" if key.modifiers == Modifiers::control() => self.open_new_task_dialog(window, cx),
            "v" if key.modifiers == Modifiers::control() && !window.has_focused_input(cx) => {
                let targets = clipboard_targets(cx);
                if targets.is_empty() {
                    return;
                }
                open_new_task_dialog_with_targets(targets, window, cx);
            }
            "f" if key.modifiers == Modifiers::control() => {
                if self.active_tab == NavTab::Settings {
                    self.active_tab = NavTab::All;
                    cx.notify();
                }
                self.search_input.focus_handle(cx).focus(window, cx);
            }
            "escape"
                if !key.modifiers.modified() && !self.search_input.read(cx).value().is_empty() =>
            {
                self.clear_search(window, cx);
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let collapsed = !self.snapshot.config.sidebar_collapsed;
        self.snapshot.config.sidebar_collapsed = collapsed;
        cx.notify();

        let ipc = &cx.global::<AppServices>().ipc;
        if let Err(err) = ipc.try_get_config().and_then(|mut cfg| {
            cfg.sidebar_collapsed = collapsed;
            ipc.update_config(cfg, false)
        }) {
            window.push_notification(
                Notification::warning(format!("未能保存侧边栏状态：{err}")),
                cx,
            );
        }
    }

    fn toggle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ipc = &cx.global::<AppServices>().ipc;
        let Ok(mut cfg) = ipc.try_get_config() else {
            return;
        };
        cfg.theme = match cfg.theme {
            ThemePreference::Dark => ThemePreference::Light,
            ThemePreference::Light => ThemePreference::System,
            ThemePreference::System => ThemePreference::Dark,
        };
        let next = cfg.theme;
        if let Err(err) = ipc.update_config(cfg, false) {
            window.push_notification(Notification::error(err), cx);
            return;
        }
        if let Some(view) = &self.settings_view {
            view.update(cx, |v, cx| {
                v.theme = next;
                cx.notify();
            });
        }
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
        let (theme_icon, tooltip) = match self.snapshot.config.theme {
            ThemePreference::Dark => (LucideIcon::Moon, "当前：深色模式 · 切换到浅色模式"),
            ThemePreference::Light => (LucideIcon::Sun, "当前：浅色模式 · 切换到跟随系统"),
            ThemePreference::System => (LucideIcon::Settings, "当前：跟随系统 · 切换到深色模式"),
        };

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
                            .tooltip("新建下载 (Ctrl+N)")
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
                            .icon(Icon::new(theme_icon))
                            .tooltip(tooltip)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_theme(window, cx);
                            })),
                    ),
            )
    }

    fn render_filter_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let sorts = TaskSortMode::OPTIONS
            .into_iter()
            .map(|(mode, label, tooltip)| {
                Button::new(("task-sort", mode as usize))
                    .ghost()
                    .small()
                    .rounded(px(99.0))
                    .label(label)
                    .tooltip(tooltip)
                    .when(mode == self.sort_mode, |button| button.primary())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.sort_mode = mode;
                        this.reset_list();
                        cx.notify();
                    }))
            });
        div()
            .h_flex()
            .w_full()
            .flex_shrink_0()
            .items_center()
            .px_4()
            .pt_3()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&self.search_input).small().cleanable(true)),
            )
            .child(div().h_flex().flex_shrink_0().gap_1().children(sorts))
    }

    fn render_task_list(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let primary = cx.theme().primary;
        let fg = cx.theme().foreground;
        let muted_fg = cx.theme().muted_foreground;
        // Scroll frames only need the visible cards, not another sort.
        let tasks = self
            .filtered_rows
            .get_or_init(|| Rc::new(self.filtered_tasks(cx)));

        if tasks.is_empty() {
            let empty = div()
                .v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .p_8();
            let query = self.search_input.read(cx).value();
            if !query.trim().is_empty()
                && self
                    .snapshot
                    .tasks
                    .iter()
                    .any(|task| self.active_tab.includes(task))
            {
                return empty
                    .child(
                        div()
                            .max_w_full()
                            .truncate()
                            .text_base()
                            .font_semibold()
                            .text_color(fg)
                            .child(format!("未找到匹配「{}」的任务", query.trim())),
                    )
                    .child(
                        Button::new("clear-task-search")
                            .ghost()
                            .small()
                            .icon(Icon::new(LucideIcon::CircleX))
                            .label("清空搜索")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.clear_search(window, cx)),
                            ),
                    )
                    .into_any_element();
            }
            return empty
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

        let tasks = Rc::clone(tasks);
        let view = cx.entity();
        let list = uniform_list("task-uniform-list", tasks.len(), move |range, _, cx| {
            let snapshot = &view.read(cx).snapshot;
            tasks[range]
                .iter()
                .filter_map(|&i| snapshot.tasks.get(i))
                .map(|task| div().w_full().pb_3().child(render_task_card(task, cx)))
                .collect()
        })
        .track_scroll(&self.list_scroll)
        .size_full();

        div()
            .size_full()
            .overflow_hidden()
            .px_4()
            .pt_3()
            .child(list)
            .into_any_element()
    }
}

impl Render for PurrAppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.first_render_logged {
            self.first_render_logged = true;
            tracing::info!("PurrAppView rendered first frame");
        }
        if self.list_tab != self.active_tab {
            self.list_tab = self.active_tab;
            self.reset_list();
        }
        let bg = cx.theme().background;
        let fg = cx.theme().foreground;
        let rpc_status = cx.global::<AppServices>().rpc_status_text();
        let rpc = parse_rpc_status_display(&rpc_status);
        let title_bar = self.render_title_bar(&rpc, cx);
        let sidebar = self.render_sidebar(&rpc, cx);
        let header = self.render_header(cx);
        let content = if self.active_tab == NavTab::Settings {
            let view = self
                .settings_view
                .get_or_insert_with(|| cx.new(|cx| SettingsView::new(window, cx)))
                .clone();
            view.into_any_element()
        } else {
            if let Some(settings) = self.settings_view.take()
                && settings.read(cx).theme != self.snapshot.config.theme
            {
                // Discard a preview that was never saved.
                AppServices::apply_theme(self.snapshot.config.theme, Some(window), cx);
            }
            self.render_task_list(cx).into_any_element()
        };
        let status_bar = self.render_status_bar(cx);

        div()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_drop(add_dropped_torrents)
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
                            .when(self.active_tab != NavTab::Settings, |el| {
                                el.child(self.render_filter_bar(cx))
                            })
                            .child(div().flex_1().min_h_0().w_full().child(content)),
                    ),
            )
            .child(status_bar)
    }
}

#[cfg(windows)]
fn taskbar_progress(
    snap: &EngineSnapshot,
) -> (crate::win32_window::TaskbarProgressState, u64, u64) {
    use crate::win32_window::TaskbarProgressState::*;
    if snap.stats.num_active == 0 {
        return (NoProgress, 0, 0);
    }
    let mut done = 0u64;
    let mut total = 0u64;
    for task in snap.tasks.iter().filter(|t| t.status == TaskStatus::Active) {
        let Some(length) = task.total_length.filter(|&len| len > 0) else {
            return (Indeterminate, 0, 0);
        };
        done = done.saturating_add(task.completed_length.min(length));
        total = total.saturating_add(length);
    }
    if total == 0 {
        (Indeterminate, 0, 0)
    } else {
        (Normal, done, total)
    }
}

#[cfg(test)]
mod tests {
    use super::{NavTab, TaskSortMode, filter_and_sort_tasks};
    use purrdl_core::{BtInfo, TaskKind, TaskSnapshot, TaskStatus};

    fn task(filename: &str, status: TaskStatus) -> TaskSnapshot {
        TaskSnapshot {
            id: filename.into(),
            kind: TaskKind::Http,
            urls: Vec::new(),
            dir: "downloads".into(),
            filename: filename.into(),
            target_path: format!("downloads/{filename}").into(),
            status,
            total_length: None,
            completed_length: 0,
            download_speed: 0,
            connections: 0,
            eta_secs: None,
            progress: 0.0,
            supports_range: false,
            segments: Vec::new(),
            heuristic: None,
            bt: None,
            options: Default::default(),
            files: Vec::new(),
            mirrors: Vec::new(),
            verifying: false,
            checksum_verified: None,
            retry_count: 0,
            error_message: None,
            created_at_ms: 0,
            updated_at_ms: 0,
        }
    }

    fn names(tasks: &[TaskSnapshot], indices: Vec<usize>) -> Vec<String> {
        indices
            .into_iter()
            .map(|i| tasks[i].filename.clone())
            .collect()
    }

    #[cfg(windows)]
    #[test]
    fn taskbar_only_aggregates_known_active_lengths() {
        use crate::win32_window::TaskbarProgressState::*;
        let mut snap = purrdl_core::EngineSnapshot::default();
        assert_eq!(super::taskbar_progress(&snap), (NoProgress, 0, 0));
        snap.stats.num_active = 2;
        snap.tasks = vec![
            task("a", TaskStatus::Active),
            task("b", TaskStatus::Active),
            task("c", TaskStatus::Paused),
        ];
        snap.tasks[0].total_length = Some(300);
        assert_eq!(super::taskbar_progress(&snap), (Indeterminate, 0, 0));
        snap.tasks[0].completed_length = 150;
        snap.tasks[1].total_length = Some(500);
        snap.tasks[1].completed_length = 200;
        assert_eq!(super::taskbar_progress(&snap), (Normal, 350, 800));
    }

    #[test]
    fn filters_by_tab_and_case_insensitive_filename_primary_url_or_hash() {
        let mut active = task("Café.ZIP", TaskStatus::Active);
        active.urls = vec![
            "https://CDN.example.org/file".into(),
            "https://mirror.org".into(),
        ];
        let mut paused = task("猫猫.iso", TaskStatus::Paused);
        paused.kind = TaskKind::BitTorrent;
        paused.bt = Some(BtInfo {
            info_hash: "abCDef01".into(),
            ..Default::default()
        });
        let tasks = [
            active,
            paused,
            task("queue", TaskStatus::Waiting),
            task("old.zip", TaskStatus::Complete),
            task("failed", TaskStatus::Error),
            task("removed", TaskStatus::Removed),
        ];
        let find = |tab, query| {
            names(
                &tasks,
                filter_and_sort_tasks(&tasks, tab, query, TaskSortMode::default()),
            )
        };

        assert_eq!(find(NavTab::All, "  ").len(), 6);
        assert_eq!(find(NavTab::Downloading, "  CAFÉ.z "), ["Café.ZIP"]);
        assert_eq!(find(NavTab::Downloading, ".zip"), ["Café.ZIP"]);
        assert_eq!(find(NavTab::All, "cdn.Example"), ["Café.ZIP"]);
        assert!(find(NavTab::Waiting, "cdn").is_empty());
        assert!(find(NavTab::All, "mirror").is_empty());
        assert_eq!(find(NavTab::Waiting, ""), ["猫猫.iso", "queue"]);
        assert_eq!(find(NavTab::Waiting, "bcDE"), ["猫猫.iso"]);
        assert_eq!(
            find(NavTab::Completed, ""),
            ["old.zip", "failed", "removed"]
        );
        assert_eq!(find(NavTab::Completed, ".ZIP"), ["old.zip"]);
        assert!(find(NavTab::All, "no such task").is_empty());
    }

    #[test]
    fn sorts_by_newest_speed_size_progress_and_name() {
        let mut a = task("alpha", TaskStatus::Active);
        a.created_at_ms = 20;
        a.download_speed = 100;
        a.total_length = Some(10_000);
        a.completed_length = 5_001;
        a.progress = 0.5001;
        let mut b = task("Beta", TaskStatus::Active);
        b.created_at_ms = 30;
        b.download_speed = 50;
        b.total_length = Some(20_000);
        b.completed_length = 10_018;
        b.progress = 0.5009;
        let mut c = task("charlie", TaskStatus::Active);
        c.created_at_ms = 10;
        c.download_speed = 100;
        c.total_length = Some(100);
        c.completed_length = 75;
        c.progress = 0.75;
        let mut d = task("Delta", TaskStatus::Paused);
        d.created_at_ms = 40;
        d.completed_length = 12_000; // Unknown total: sort by downloaded bytes.
        let tasks = [c, a, d, b];
        let sorted = |mode| names(&tasks, filter_and_sort_tasks(&tasks, NavTab::All, "", mode));

        assert_eq!(TaskSortMode::default(), TaskSortMode::Newest);
        assert_eq!(
            sorted(TaskSortMode::Newest),
            ["Delta", "Beta", "alpha", "charlie"]
        );
        assert_eq!(
            sorted(TaskSortMode::Speed),
            ["alpha", "charlie", "Beta", "Delta"]
        );
        assert_eq!(
            sorted(TaskSortMode::Size),
            ["Beta", "Delta", "alpha", "charlie"]
        );
        // The two 50% rows share a per-mille key and retain their input order.
        assert_eq!(
            sorted(TaskSortMode::Progress),
            ["charlie", "alpha", "Beta", "Delta"]
        );
        assert_eq!(
            sorted(TaskSortMode::Name),
            ["alpha", "Beta", "charlie", "Delta"]
        );
    }
}
