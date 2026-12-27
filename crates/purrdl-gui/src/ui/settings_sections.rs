use super::fields::{directory_input, field as setting_field, section_card};
use super::settings_view::SettingsView;
use crate::app_state::AppServices;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, Textarea};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme, Icon, Sizable, StyledExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use purrdl_core::{DEFAULT_PUBLIC_TRACKERS, FileConflictPolicy, HostProfile, ThemePreference};

impl SettingsView {
    pub(super) fn render_general_section(&self, cx: &mut Context<Self>) -> Div {
        let muted_fg = cx.theme().muted_foreground;
        let theme_buttons = [
            (ThemePreference::System, "跟随系统"),
            (ThemePreference::Dark, "深色模式"),
            (ThemePreference::Light, "浅色模式"),
        ]
        .into_iter()
        .map(|(pref, label)| {
            Button::new(("theme", pref as usize))
                .small()
                .ghost()
                .label(label)
                .when(self.theme == pref, |b| b.primary())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.theme = pref;
                    AppServices::apply_theme(pref, Some(window), cx);
                    cx.notify();
                }))
        });
        let card = section_card("常规、自启动与系统通知", cx)
            .child(setting_field(
                "外观主题",
                div().h_flex().gap_1().children(theme_buttons),
                cx,
            ))
            .child(setting_field(
                "默认下载目录",
                directory_input(&self.download_dir),
                cx,
            ))
            .child(toggle_row(
                "按文件扩展名自动分类归档",
                Some(
                    "默认目录按类型分到 Archives / Programs / Videos / Music / Documents 子文件夹",
                ),
                Switch::new("auto-categorize")
                    .checked(self.auto_categorize)
                    .on_change(cx.listener(|this, value, _, cx| {
                        this.auto_categorize = *value;
                        cx.notify();
                    })),
                cx,
            ))
            .child(
                div()
                    .h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .child(div().text_sm().child("同名文件处理策略"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child("目标目录已存在同名文件时自动重命名、跳过或覆盖"),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .flex_shrink_0()
                            .gap_1()
                            .child(conflict_policy_btn(
                                "conflict-rename",
                                "自动重命名",
                                FileConflictPolicy::Rename,
                                self.file_conflict_policy,
                                cx,
                            ))
                            .child(conflict_policy_btn(
                                "conflict-skip",
                                "跳过已存在",
                                FileConflictPolicy::Skip,
                                self.file_conflict_policy,
                                cx,
                            ))
                            .child(conflict_policy_btn(
                                "conflict-overwrite",
                                "覆盖旧文件",
                                FileConflictPolicy::Overwrite,
                                self.file_conflict_policy,
                                cx,
                            )),
                    ),
            )
            .child(toggle_row(
                "开机自动启动（静默驻留托盘）",
                Some(
                    "Windows 登录时自动以 --minimized 启动后台守护进程（~3.5 MB 内存），不弹窗打扰",
                ),
                Switch::new("auto-start-switch")
                    .checked(self.auto_start)
                    .on_change(cx.listener(|this, checked, _, cx| {
                        this.auto_start = *checked;
                        cx.notify();
                    })),
                cx,
            ))
            .child(toggle_row(
                "下载完成时发送系统通知",
                Some("通过 Windows 原生通知中心提醒任务已保存（点击通知直接跳转到下载目录）"),
                Switch::new("notify-complete-switch")
                    .checked(self.notify_on_complete)
                    .on_change(cx.listener(|this, checked, _, cx| {
                        this.notify_on_complete = *checked;
                        cx.notify();
                    })),
                cx,
            ))
            .child(toggle_row(
                "收到远程推送时发送系统通知",
                Some("浏览器插件或 Aria2 客户端推送新任务时提醒（点击通知可唤起主窗口）"),
                Switch::new("notify-rpc-push-switch")
                    .checked(self.notify_on_rpc_push)
                    .on_change(cx.listener(|this, checked, _, cx| {
                        this.notify_on_rpc_push = *checked;
                        cx.notify();
                    })),
                cx,
            ))
            .child(toggle_row(
                "下载失败时发送系统通知",
                Some("任务发生异常中断时推送错误通知"),
                Switch::new("notify-error-switch")
                    .checked(self.notify_on_error)
                    .on_change(cx.listener(|this, checked, _, cx| {
                        this.notify_on_error = *checked;
                        cx.notify();
                    })),
                cx,
            ))
            .child(toggle_row(
                "关闭窗口时最小化到系统托盘",
                Some("关闭主窗口后自动回收界面与显存，仅保留超轻量后台下载引擎与 RPC 服务"),
                Switch::new("close-to-tray-switch")
                    .checked(self.minimize_to_tray)
                    .on_change(cx.listener(|this, checked, _, cx| {
                        this.minimize_to_tray = *checked;
                        cx.notify();
                    })),
                cx,
            ))
            .child(toggle_row(
                "启动时默认最小化到托盘",
                Some("直接打开种子、磁力链接或下载地址时仍显示新建任务窗口"),
                Switch::new("start-minimized")
                    .checked(self.start_minimized)
                    .on_change(cx.listener(|this, value, _, cx| {
                        this.start_minimized = *value;
                        cx.notify();
                    })),
                cx,
            ));
        #[cfg(windows)]
        let card = card
            .child(toggle_row(
                "关联本地 .torrent 种子文件",
                Some("双击种子文件时使用 PurrDL 预览内容"),
                Switch::new("assoc-torrent")
                    .checked(self.assoc_torrent)
                    .on_change(cx.listener(|this, value, _, cx| {
                        this.assoc_torrent = *value;
                        cx.notify();
                    })),
                cx,
            ))
            .child(toggle_row(
                "关联 magnet: 磁力链接协议",
                Some("使用 PurrDL 打开浏览器中的磁力链接"),
                Switch::new("assoc-magnet")
                    .checked(self.assoc_magnet)
                    .on_change(cx.listener(|this, value, _, cx| {
                        this.assoc_magnet = *value;
                        cx.notify();
                    })),
                cx,
            ));
        #[cfg(not(windows))]
        let card = card.child(
            div()
                .text_xs()
                .text_color(muted_fg)
                .child(".torrent / magnet: 关联仅适用于 Windows"),
        );
        card
    }

    pub(super) fn render_engine_section(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted;
        let muted_fg = cx.theme().muted_foreground;
        let host_count = self.host_profiles.len();
        let host_summary = format_host_summary(&self.host_profiles);

        section_card("多线程启发式下载引擎", cx)
            .child(toggle_row(
                "默认启用启发式动态下载（推荐）",
                Some("自动结合文件体积、实时边际吞吐与站点历史画像调优线程数；宽带饱和或触发 429 自动刹车"),
                Switch::new("lazy-ramp-up-switch")
                    .checked(self.lazy_ramp_up)
                    .on_change(cx.listener(|this, checked, _, cx| {
                        this.lazy_ramp_up = *checked;
                        cx.notify();
                    })),
                cx,
            ))
            .child(
                div()
                    .h_flex()
                    .gap_3()
                    .child(setting_field("最大同时下载任务数 (1-32)", Input::new(&self.max_concurrent), cx).flex_1())
                    .child(setting_field("启发式自动上限 (2-32 线程)", Input::new(&self.heuristic_max_splits), cx).flex_1())
                    .child(setting_field("手动模式默认线程数 (1-32)", Input::new(&self.default_splits), cx).flex_1()),
            )
            .child(
                div()
                    .h_flex()
                    .gap_3()
                    .child(setting_field("全局限速 (KB/s，0 不限速)", Input::new(&self.speed_limit_kbps), cx).flex_1())
                    .child(setting_field("单任务默认限速 (KB/s，0 不限速)", Input::new(&self.task_limit_kbps), cx).flex_1()),
            )
            .child(div().h_flex().gap_3()
                .child(setting_field("失败自动重试次数 (0-20)", Input::new(&self.max_retries), cx).flex_1())
                .child(setting_field("重试等待秒数 (0-60)", Input::new(&self.retry_wait_secs), cx).flex_1()))
            .child(setting_field("默认 User-Agent", Input::new(&self.user_agent), cx))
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
            )
    }

    pub(super) fn render_schedule_section(&self, cx: &mut Context<Self>) -> Div {
        section_card("计划时段限速", cx)
            .child(toggle_row(
                "启用计划时段自动限速",
                Some("按本地时间覆盖全局限速，支持跨午夜；起止相同表示全天，0 表示不限速。"),
                Switch::new("schedule-enabled")
                    .checked(self.schedule_limit_enabled)
                    .on_change(cx.listener(|this, value, _, cx| {
                        this.schedule_limit_enabled = *value;
                        cx.notify();
                    })),
                cx,
            ))
            .child(
                div()
                    .h_flex()
                    .gap_3()
                    .child(
                        setting_field("开始时间 (HH:MM)", Input::new(&self.schedule_start), cx)
                            .flex_1(),
                    )
                    .child(
                        setting_field("结束时间 (HH:MM)", Input::new(&self.schedule_end), cx)
                            .flex_1(),
                    )
                    .child(
                        setting_field(
                            "时段内全局限速 (KB/s)",
                            Input::new(&self.schedule_limit_kbps),
                            cx,
                        )
                        .flex_1(),
                    ),
            )
    }

    pub(super) fn render_bt_section(&self, cx: &mut Context<Self>) -> Div {
        section_card("BitTorrent / 磁力引擎（按需惰性加载）", cx)
            .child(toggle_row(
                "启用 BitTorrent / 磁力链下载",
                Some("支持 magnet:? 磁力链接、本地 .torrent 文件与 Aria2 aria2.addTorrent 推送；空闲 15 秒后自动释放 BT 引擎内存"),
                Switch::new("bt-enable-switch")
                    .checked(self.bt_enabled)
                    .on_change(cx.listener(|this, checked, _, cx| {
                        this.bt_enabled = *checked;
                        cx.notify();
                    })),
                cx,
            ))
            .child(toggle_row(
                "启用 DHT 分布式网络",
                Some("无需中心 Tracker 即可通过 DHT 节点发现磁力元数据与 Peer"),
                Switch::new("bt-dht-switch")
                    .checked(self.bt_enable_dht)
                    .on_change(cx.listener(|this, checked, _, cx| {
                        this.bt_enable_dht = *checked;
                        cx.notify();
                    })),
                cx,
            ))
            .child(toggle_row(
                "下载完成后继续做种",
                Some("默认关闭：下载达 100% 后自动完成并释放后台内存；开启后保持做种直到手动暂停"),
                Switch::new("bt-seed-switch")
                    .checked(self.bt_seed_after_complete)
                    .on_change(cx.listener(|this, checked, _, cx| {
                        this.bt_seed_after_complete = *checked;
                        cx.notify();
                    })),
                cx,
            ))
            .child(
                div()
                    .h_flex()
                    .gap_3()
                    .child(setting_field("BT 监听端口 (0 为自动分配)", Input::new(&self.bt_listen_port), cx).flex_1())
                    .child(setting_field("BT 上传限速 (KB/s，0 不限速)", Input::new(&self.bt_upload_limit_kbps), cx).flex_1()),
            )
            .child(setting_field("BitTorrent 公共 Tracker 注入（每行一个 URL）", Textarea::new(&self.bt_trackers), cx))
            .child(div().h_flex().justify_end().child(Button::new("fill-trackers").small().ghost().label("填入精选公共 Tracker")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.bt_trackers.update(cx, |state, cx| {
                        let value = state.value();
                        let mut urls: Vec<_> = value.lines().map(str::trim).filter(|url| !url.is_empty()).collect();
                        for &url in DEFAULT_PUBLIC_TRACKERS {
                            if !urls.contains(&url) { urls.push(url); }
                        }
                        state.set_value(urls.join("\n"), window, cx);
                    });
                }))))
    }

    pub(super) fn render_rpc_section(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted;
        let muted_fg = cx.theme().muted_foreground;
        let rpc_addr = self.rpc_listen_addr.read(cx).value().trim().to_string();
        let rpc_url = format!(
            "http://{}/jsonrpc",
            if rpc_addr.is_empty() {
                "127.0.0.1:6800"
            } else {
                &rpc_addr
            }
        );

        section_card("Aria2 JSON-RPC 2.0 兼容推送", cx)
            .child(toggle_row(
                "启用 Aria2 JSON-RPC 服务",
                Some("兼容 Aria2 Explorer、AriaNg、油猴脚本等浏览器插件的 HTTP / WebSocket 推送"),
                Switch::new("rpc-enable-switch")
                    .checked(self.rpc_enabled)
                    .on_change(cx.listener(|this, checked, _, cx| {
                        this.rpc_enabled = *checked;
                        cx.notify();
                    })),
                cx,
            ))
            .child(
                div()
                    .h_flex()
                    .gap_3()
                    .child(div().flex_1().child(setting_field(
                        "监听地址",
                        Input::new(&self.rpc_listen_addr),
                        cx,
                    )))
                    .child(div().flex_1().child(setting_field(
                        "RPC Secret Token (可选)",
                        Input::new(&self.rpc_secret),
                        cx,
                    ))),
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
                                cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
                                this.notice =
                                    Some(("已复制 Aria2 JSON-RPC 地址到剪贴板".into(), false));
                                cx.notify();
                            }))
                    }),
            )
    }
}

fn format_host_summary(profiles: &[HostProfile]) -> String {
    let count = profiles.len();
    if count == 0 {
        return "尚未学习任何站点画像（启用启发式下载后自动记录）".to_string();
    }
    let preview: Vec<String> = profiles
        .iter()
        .take(3)
        .map(|p| match p.rate_limit_cap {
            Some(cap) => format!("{} (429上限 {})", p.host, cap),
            None => format!("{} (最优 {} 线程)", p.host, p.optimal_splits),
        })
        .collect();
    let suffix = if count > 3 {
        format!(" 等 {count} 个站点")
    } else {
        String::new()
    };
    format!("已学习 {count} 个站点：{}{} ", preview.join(" · "), suffix)
}

fn toggle_row(
    title: &'static str,
    subtitle: Option<&'static str>,
    switch: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    let muted_fg = cx.theme().muted_foreground;
    div()
        .h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap_4()
        .child(
            div()
                .v_flex()
                .flex_1()
                .min_w_0()
                .whitespace_normal()
                .child(div().text_sm().child(title))
                .when_some(subtitle, |el, desc| {
                    el.child(div().w_full().text_xs().text_color(muted_fg).child(desc))
                }),
        )
        .child(div().flex_shrink_0().child(switch))
}

fn conflict_policy_btn(
    id: &'static str,
    label: &'static str,
    policy: FileConflictPolicy,
    current: FileConflictPolicy,
    cx: &mut Context<SettingsView>,
) -> impl IntoElement {
    let btn = Button::new(id).small().label(label);
    let btn = if current == policy {
        btn.primary()
    } else {
        btn.ghost()
    };
    btn.on_click(cx.listener(move |this, _, _, cx| {
        this.file_conflict_policy = policy;
        cx.notify();
    }))
}
