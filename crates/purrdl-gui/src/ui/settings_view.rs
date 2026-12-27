use super::fields::{format_kbps, parse_kbps};
use crate::app_state::AppServices;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::component::{ActiveTheme, Icon, StyledExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use purrdl_core::{AppConfig, CloseAction, FileConflictPolicy, HostProfile, ThemePreference};
use std::ops::RangeInclusive;
use std::str::FromStr;

fn format_minutes(minutes: u16) -> String {
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

fn parse_minutes(raw: &str) -> Option<u16> {
    let (hour, minute) = raw.trim().split_once(':')?;
    if hour.len() != 2
        || minute.len() != 2
        || !hour
            .bytes()
            .chain(minute.bytes())
            .all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let (h, m) = (hour.parse::<u16>().ok()?, minute.parse::<u16>().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

fn number<T: FromStr + PartialOrd + std::fmt::Display>(
    field: &Entity<InputState>,
    label: &str,
    range: RangeInclusive<T>,
    cx: &App,
) -> Result<T, String> {
    field
        .read(cx)
        .value()
        .trim()
        .parse::<T>()
        .ok()
        .filter(|n| range.contains(n))
        .ok_or_else(|| format!("{label}请输入 {} 至 {} 的整数", range.start(), range.end()))
}

pub struct SettingsView {
    pub(super) download_dir: Entity<InputState>,
    pub(super) max_concurrent: Entity<InputState>,
    pub(super) heuristic_max_splits: Entity<InputState>,
    pub(super) default_splits: Entity<InputState>,
    pub(super) speed_limit_kbps: Entity<InputState>,
    pub(super) task_limit_kbps: Entity<InputState>,
    pub(super) max_retries: Entity<InputState>,
    pub(super) retry_wait_secs: Entity<InputState>,
    pub(super) schedule_start: Entity<InputState>,
    pub(super) schedule_end: Entity<InputState>,
    pub(super) schedule_limit_kbps: Entity<InputState>,
    pub(super) user_agent: Entity<InputState>,
    pub(super) proxy: Entity<InputState>,
    pub(super) bt_listen_port: Entity<InputState>,
    pub(super) bt_upload_limit_kbps: Entity<InputState>,
    pub(super) bt_trackers: Entity<TextareaState>,
    pub(super) rpc_listen_addr: Entity<InputState>,
    pub(super) rpc_secret: Entity<InputState>,
    pub(super) rpc_enabled: bool,
    pub(super) lazy_ramp_up: bool,
    pub(super) minimize_to_tray: bool,
    pub(super) theme: ThemePreference,
    pub(super) auto_start: bool,
    pub(super) start_minimized: bool,
    pub(super) auto_categorize: bool,
    pub(super) assoc_torrent: bool,
    pub(super) assoc_magnet: bool,
    pub(super) schedule_limit_enabled: bool,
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
        let bt_trackers = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(4)
                .placeholder("每行一个 udp:// 或 http(s):// Tracker 地址")
                .default_value(cfg.bt_trackers.join("\n"))
        });
        let rpc_secret = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .default_value(cfg.rpc_secret)
                .placeholder("留空表示无需 token 鉴权")
        });
        let proxy = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(cfg.proxy.unwrap_or_default())
                .placeholder("留空自动跟随系统代理，或手动填 http://127.0.0.1:7890")
        });
        let mut input =
            |value: String| cx.new(|cx| InputState::new(window, cx).default_value(value));
        Self {
            download_dir: input(cfg.download_dir.to_string_lossy().into_owned()),
            max_concurrent: input(cfg.max_concurrent_downloads.to_string()),
            heuristic_max_splits: input(cfg.heuristic_max_splits.to_string()),
            default_splits: input(cfg.default_splits.to_string()),
            speed_limit_kbps: input(format_kbps(cfg.max_overall_download_limit)),
            task_limit_kbps: input(format_kbps(cfg.max_task_download_limit)),
            max_retries: input(cfg.max_retries.to_string()),
            retry_wait_secs: input(cfg.retry_wait_secs.to_string()),
            schedule_start: input(format_minutes(cfg.schedule_start_minute)),
            schedule_end: input(format_minutes(cfg.schedule_end_minute)),
            schedule_limit_kbps: input(format_kbps(cfg.schedule_download_limit)),
            user_agent: input(cfg.user_agent),
            proxy,
            bt_listen_port: input(cfg.bt_listen_port.to_string()),
            bt_upload_limit_kbps: input(format_kbps(cfg.bt_max_upload_limit)),
            bt_trackers,
            rpc_listen_addr: input(cfg.rpc_listen_addr),
            rpc_secret,
            rpc_enabled: cfg.rpc_enabled,
            lazy_ramp_up: cfg.lazy_ramp_up,
            minimize_to_tray: cfg.close_action == CloseAction::MinimizeToTray,
            theme: cfg.theme,
            auto_start: cfg.auto_start,
            start_minimized: cfg.start_minimized,
            auto_categorize: cfg.auto_categorize,
            assoc_torrent: cfg.assoc_torrent,
            assoc_magnet: cfg.assoc_magnet,
            schedule_limit_enabled: cfg.schedule_limit_enabled,
            notify_on_complete: cfg.notify_on_complete,
            notify_on_error: cfg.notify_on_error,
            notify_on_rpc_push: cfg.notify_on_rpc_push,
            bt_enabled: cfg.bt_enabled,
            bt_enable_dht: cfg.bt_enable_dht,
            bt_seed_after_complete: cfg.bt_seed_after_complete,
            file_conflict_policy: cfg.file_conflict_policy,
            host_profiles: ipc.list_host_profiles(),
            notice: None,
        }
    }

    fn save(&self, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        let ipc = &cx.global::<AppServices>().ipc;
        // The sidebar and window placement can change while settings are open.
        let prev = ipc.try_get_config()?;
        let text = |s: &Entity<InputState>| s.read(cx).value().trim().to_owned();
        let dir = text(&self.download_dir);
        let proxy = text(&self.proxy);
        let next = AppConfig {
            download_dir: if dir.is_empty() {
                prev.download_dir
            } else {
                dir.into()
            },
            max_concurrent_downloads: number(&self.max_concurrent, "最大任务数", 1..=32, cx)?,
            default_splits: number(&self.default_splits, "固定线程数", 1..=32, cx)?,
            lazy_ramp_up: self.lazy_ramp_up,
            heuristic_max_splits: number(&self.heuristic_max_splits, "启发式上限", 2..=32, cx)?,
            max_overall_download_limit: parse_kbps(&text(&self.speed_limit_kbps))?,
            max_task_download_limit: parse_kbps(&text(&self.task_limit_kbps))?,
            max_retries: number(&self.max_retries, "重试次数", 0..=20, cx)?,
            retry_wait_secs: number(&self.retry_wait_secs, "重试等待秒数", 0..=60, cx)?,
            schedule_limit_enabled: self.schedule_limit_enabled,
            schedule_start_minute: parse_minutes(&text(&self.schedule_start))
                .ok_or("开始时间请输入 HH:MM（00:00 至 23:59）")?,
            schedule_end_minute: parse_minutes(&text(&self.schedule_end))
                .ok_or("结束时间请输入 HH:MM（00:00 至 23:59）")?,
            schedule_download_limit: parse_kbps(&text(&self.schedule_limit_kbps))?,
            rpc_enabled: self.rpc_enabled,
            rpc_listen_addr: text(&self.rpc_listen_addr),
            rpc_secret: text(&self.rpc_secret),
            close_action: if self.minimize_to_tray {
                CloseAction::MinimizeToTray
            } else {
                CloseAction::Quit
            },
            start_minimized: self.start_minimized,
            auto_categorize: self.auto_categorize,
            assoc_torrent: self.assoc_torrent,
            assoc_magnet: self.assoc_magnet,
            theme: self.theme,
            sidebar_collapsed: prev.sidebar_collapsed,
            user_agent: text(&self.user_agent),
            proxy: (!proxy.is_empty()).then_some(proxy),
            notify_on_complete: self.notify_on_complete,
            notify_on_error: self.notify_on_error,
            notify_on_rpc_push: self.notify_on_rpc_push,
            auto_start: self.auto_start,
            bt_enabled: self.bt_enabled,
            bt_enable_dht: self.bt_enable_dht,
            bt_listen_port: number(&self.bt_listen_port, "BT 端口", 0..=u16::MAX, cx)?,
            bt_seed_after_complete: self.bt_seed_after_complete,
            bt_max_upload_limit: parse_kbps(&text(&self.bt_upload_limit_kbps))?,
            bt_trackers: self
                .bt_trackers
                .read(cx)
                .value()
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect(),
            file_conflict_policy: self.file_conflict_policy,
            ..prev
        }
        .normalized();
        let rpc_changed =
            next.rpc_enabled != prev.rpc_enabled || next.rpc_listen_addr != prev.rpc_listen_addr;
        ipc.update_config(next, rpc_changed)?;
        AppServices::apply_theme(self.theme, Some(window), cx);
        Ok(())
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let danger = cx.theme().danger;
        let success = cx.theme().success;
        div()
            .v_flex()
            .size_full()
            .child(
                div()
                    .id("settings-scroll")
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_5()
                    .gap_5()
                    .child(self.render_general_section(cx))
                    .child(self.render_engine_section(cx))
                    .child(self.render_schedule_section(cx))
                    .child(self.render_bt_section(cx))
                    .child(self.render_rpc_section(cx)),
            )
            .child(
                div()
                    .h_flex()
                    .w_full()
                    .items_center()
                    .justify_end()
                    .gap_3()
                    .px_5()
                    .py_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .when_some(self.notice.clone(), |el, (msg, is_err)| {
                        let color = if is_err { danger } else { success };
                        el.child(div().text_sm().flex_1().text_color(color).child(msg))
                    })
                    .child(
                        Button::new("save-settings")
                            .primary()
                            .icon(Icon::new(LucideIcon::Check))
                            .label("保存并应用设置")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.notice = Some(match this.save(window, cx) {
                                    Ok(()) => ("配置已保存并立即生效".into(), false),
                                    Err(err) => (format!("保存失败: {err}"), true),
                                });
                                cx.notify();
                            })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{format_minutes, parse_minutes};

    #[test]
    fn schedule_clock_roundtrips_every_minute() {
        assert_eq!(format_minutes(540), "09:00");
        assert_eq!(parse_minutes(" 09:00 "), Some(540));
        for minute in 0..1440 {
            assert_eq!(parse_minutes(&format_minutes(minute)), Some(minute));
        }
    }

    #[test]
    fn schedule_clock_rejects_invalid_times() {
        for bad in [
            "",
            "9:00",
            "00:0",
            "+1:10",
            "00:+5",
            "12:60",
            "24:00",
            "-1:00",
            "01:02:03",
            "９:００",
        ] {
            assert_eq!(parse_minutes(bad), None, "{bad}");
        }
    }
}
