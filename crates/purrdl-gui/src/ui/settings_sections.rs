use super::settings_view::SettingsView;
use crate::app_state::AppServices;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::Input;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme, Icon, Sizable, StyledExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use purrdl_core::{FileConflictPolicy, HostProfile, ThemePreference};

impl SettingsView {
    pub(super) fn render_general_section(&self, cx: &mut Context<Self>) -> Div {
        let muted_fg = cx.theme().muted_foreground;
        section_card("常规、自启动与系统通知", cx)
            .child(setting_field(
                "默认下载目录",
                Input::new(&self.download_dir),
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
                "深色外观模式",
                None,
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
                cx,
            ))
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
                    .child(
                        div()
                            .flex_1()
                            .child(setting_field("BT 监听端口 (0 为自动分配)", Input::new(&self.bt_listen_port), cx)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .child(setting_field("BT 上传限速 (KB/s，0 不限速)", Input::new(&self.bt_upload_limit_kbps), cx)),
                    ),
            )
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
                .child(div().text_sm().child(title))
                .when_some(subtitle, |el, desc| {
                    el.child(div().text_xs().text_color(muted_fg).child(desc))
                }),
        )
        .child(switch)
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
