use crate::app_state::AppServices;
use crate::format::{format_bytes, format_eta, format_speed};
use crate::ui::remove_dialog::open_remove_task_dialog;
use crate::ui::task_detail_dialog::open_task_detail_dialog;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme, Icon, Sizable, StyledExt, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use purrdl_core::{HeuristicPhase, TaskKind, TaskSnapshot, TaskStatus};

pub fn render_task_card(task: &TaskSnapshot, cx: &App) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let id = &task.id;
    let target_path = task.target_path.clone();
    #[cfg(not(windows))]
    let dir_path = task.dir.clone();
    let is_bt = task.kind == TaskKind::BitTorrent;
    let is_seeding = task.bt.as_ref().is_some_and(|b| b.seeding);

    let (status_label, status_color, status_icon) = match task.status {
        TaskStatus::Active if is_seeding => ("做种中", theme.success, LucideIcon::Download),
        TaskStatus::Active => ("下载中", theme.primary, LucideIcon::Download),
        TaskStatus::Waiting => ("等待中", theme.warning, LucideIcon::Clock),
        TaskStatus::Paused => ("已暂停", theme.muted_foreground, LucideIcon::Pause),
        TaskStatus::Complete => ("已完成", theme.success, LucideIcon::CircleCheck),
        TaskStatus::Error => ("失败", theme.danger, LucideIcon::CircleAlert),
        TaskStatus::Removed => ("已移除", theme.muted_foreground, LucideIcon::Trash),
    };

    let percent = (task.progress * 100.0).clamp(0.0, 100.0);
    let size_text = match task.total_length {
        Some(total) => format!(
            "{} / {} ({:.1}%)",
            format_bytes(task.completed_length),
            format_bytes(total),
            percent
        ),
        None => format_bytes(task.completed_length),
    };

    let primary_btn = match task.status {
        TaskStatus::Active | TaskStatus::Waiting => {
            let pid = id.clone();
            Some(
                Button::new(SharedString::from(format!("pause-{id}")))
                    .ghost()
                    .small()
                    .icon(Icon::new(LucideIcon::Pause))
                    .tooltip("暂停")
                    .on_click(move |_, _, cx| {
                        let _ = cx.global::<AppServices>().ipc.pause(&pid);
                    }),
            )
        }
        TaskStatus::Paused | TaskStatus::Error => {
            let rid = id.clone();
            Some(
                Button::new(SharedString::from(format!("resume-{id}")))
                    .ghost()
                    .small()
                    .icon(Icon::new(if task.status == TaskStatus::Error {
                        LucideIcon::RotateCw
                    } else {
                        LucideIcon::Play
                    }))
                    .tooltip(if task.status == TaskStatus::Error {
                        "重试"
                    } else {
                        "继续下载"
                    })
                    .on_click(move |_, _, cx| {
                        let _ = cx.global::<AppServices>().ipc.unpause(&rid);
                    }),
            )
        }
        TaskStatus::Complete => {
            let open_file_path = target_path.clone();
            Some(
                Button::new(SharedString::from(format!("open-file-{id}")))
                    .ghost()
                    .small()
                    .icon(Icon::new(LucideIcon::ExternalLink))
                    .tooltip("打开文件")
                    .on_click(move |_, _, _| {
                        let _ = open::that(&open_file_path);
                    }),
            )
        }
        TaskStatus::Removed => None,
    };

    let copy_url_btn = task.urls.first().map(|url| {
        let url = url.clone();
        Button::new(SharedString::from(format!("copy-url-{id}")))
            .ghost()
            .small()
            .icon(Icon::new(LucideIcon::Copy))
            .tooltip("复制下载链接")
            .on_click(move |_, window, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                window.push_notification(Notification::success("已复制下载链接"), cx);
            })
    });

    let detail_id = id.clone();
    let detail_btn = Button::new(SharedString::from(format!("detail-{id}")))
        .ghost()
        .small()
        .icon(Icon::new(LucideIcon::Eye))
        .tooltip("任务详情")
        .on_click(move |_, window, cx| open_task_detail_dialog(detail_id.clone(), window, cx));

    #[cfg(windows)]
    let select_path = target_path.clone();
    let open_dir_btn = Button::new(SharedString::from(format!("open-dir-{id}")))
        .ghost()
        .small()
        .icon(Icon::new(LucideIcon::FolderOpen))
        .tooltip("打开所在文件夹")
        .on_click(move |_, _, _| {
            #[cfg(windows)]
            crate::win32_window::reveal_path_in_explorer(&select_path);
            #[cfg(not(windows))]
            let _ = open::that(&dir_path);
        });

    let remove_id = id.clone();
    let filename = task.filename.clone();
    let remove_btn = Button::new(SharedString::from(format!("remove-{id}")))
        .ghost()
        .small()
        .icon(Icon::new(LucideIcon::Trash))
        .tooltip("移除任务（可选同时删除本地文件；按住 Shift 点击直接移除记录）")
        .on_click(move |event, window, cx| {
            if event.modifiers().shift {
                if let Err(err) = cx.global::<AppServices>().ipc.remove(&remove_id, false) {
                    window
                        .push_notification(Notification::error(format!("移除任务失败：{err}")), cx);
                }
            } else {
                open_remove_task_dialog(
                    remove_id.clone(),
                    filename.clone(),
                    target_path.clone(),
                    window,
                    cx,
                );
            }
        });

    // uniform_list measures just one row. Keep badges and details on one line.
    div()
        .v_flex()
        .w_full()
        .h(rems(6.0))
        .whitespace_nowrap()
        .justify_between()
        .p_3()
        .rounded(px(10.0))
        .bg(theme.secondary.opacity(0.45))
        .border_1()
        .border_color(theme.border)
        .child(
            div()
                .h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .flex_1()
                        .child(
                            Icon::new(status_icon)
                                .size(px(16.0))
                                .text_color(status_color),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .text_sm()
                                .font_semibold()
                                .text_color(theme.foreground)
                                .line_clamp(1)
                                .truncate()
                                .child(task.filename.clone()),
                        )
                        .when(is_bt, |el| {
                            el.child(
                                div()
                                    .px_2()
                                    .py(px(2.0))
                                    .rounded(px(999.0))
                                    .bg(theme.primary.opacity(0.18))
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(theme.primary)
                                    .child("BT"),
                            )
                        })
                        .child(
                            div()
                                .px_2()
                                .py(px(2.0))
                                .rounded(px(999.0))
                                .bg(status_color.opacity(0.16))
                                .text_xs()
                                .text_color(status_color)
                                .child(status_label),
                        )
                        .when(
                            task.verifying || task.checksum_verified == Some(true),
                            |el| {
                                let (label, color) = if task.verifying {
                                    ("校验中...", theme.primary)
                                } else {
                                    ("校验通过", theme.success)
                                };
                                el.child(
                                    div()
                                        .px_2()
                                        .py(px(2.0))
                                        .rounded(px(99.0))
                                        .bg(color.opacity(0.13))
                                        .text_xs()
                                        .text_color(color)
                                        .child(label),
                                )
                            },
                        )
                        .when(task.status == TaskStatus::Active && !task.verifying, |el| {
                            if let Some(ref bt) = task.bt {
                                let (badge_text, badge_color) = if bt.seeding {
                                    (format!("做种 · Peers {}", bt.peers_live), theme.success)
                                } else {
                                    (
                                        format!("Peers {} · 做种 {}", bt.peers_live, bt.seeders),
                                        theme.primary,
                                    )
                                };
                                el.child(
                                    div()
                                        .px_2()
                                        .py(px(2.0))
                                        .rounded(px(999.0))
                                        .bg(badge_color.opacity(0.14))
                                        .text_xs()
                                        .text_color(badge_color)
                                        .child(badge_text),
                                )
                            } else if let Some(ref h) = task.heuristic {
                                let (badge_text, badge_color) = match h.phase {
                                    HeuristicPhase::Probing => (
                                        format!(
                                            "启发式 · 爬坡 {}/{}",
                                            h.current_workers, h.max_workers
                                        ),
                                        theme.primary,
                                    ),
                                    HeuristicPhase::HostLearned => (
                                        format!(
                                            "启发式 · 站点记忆 {}/{}",
                                            h.current_workers, h.max_workers
                                        ),
                                        theme.primary,
                                    ),
                                    HeuristicPhase::Saturated => (
                                        format!("启发式 · 饱和锁定 {} 线程", h.current_workers),
                                        theme.success,
                                    ),
                                    HeuristicPhase::RateLimited => (
                                        format!("启发式 · 429 保护 {} 线程", h.current_workers),
                                        theme.warning,
                                    ),
                                    HeuristicPhase::SpeedCapped => (
                                        format!("启发式 · 限速锁定 {} 线程", h.current_workers),
                                        theme.muted_foreground,
                                    ),
                                    HeuristicPhase::SingleStream => {
                                        ("启发式 · 单流极速".to_string(), theme.muted_foreground)
                                    }
                                    HeuristicPhase::Fixed => (
                                        format!("固定 {} 线程", h.current_workers),
                                        theme.muted_foreground,
                                    ),
                                };
                                el.child(
                                    div()
                                        .px_2()
                                        .py(px(2.0))
                                        .rounded(px(999.0))
                                        .bg(badge_color.opacity(0.14))
                                        .text_xs()
                                        .text_color(badge_color)
                                        .child(badge_text),
                                )
                            } else if task.connections > 0 {
                                el.child(
                                    div()
                                        .px_2()
                                        .py(px(2.0))
                                        .rounded(px(999.0))
                                        .bg(theme.accent.opacity(0.5))
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(format!("{} 线程", task.connections)),
                                )
                            } else {
                                el
                            }
                        }),
                )
                .child(
                    div()
                        .h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .when_some(primary_btn, |el, btn| el.child(btn))
                        .child(detail_btn)
                        .when_some(copy_url_btn, |el, btn| el.child(btn))
                        .child(open_dir_btn)
                        .child(remove_btn),
                ),
        )
        .child(render_segment_progress_bar(task, status_color, cx))
        .child(
            div()
                .h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_3()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(div().flex_shrink_0().child(size_text))
                .child(
                    div()
                        .h_flex()
                        .min_w_0()
                        .items_center()
                        .gap_3()
                        .when(task.status == TaskStatus::Active, |el| {
                            let bt_up = task.bt.as_ref().map(|b| b.upload_speed).unwrap_or(0);
                            let bt_uploaded =
                                task.bt.as_ref().map(|b| b.uploaded_bytes).unwrap_or(0);
                            el.when(!is_seeding, |el| {
                                el.child(
                                    div()
                                        .font_semibold()
                                        .text_color(theme.primary)
                                        .child(format!("↓ {}", format_speed(task.download_speed))),
                                )
                            })
                            .when(bt_up > 0 || is_seeding, |el| {
                                el.child(
                                    div()
                                        .font_semibold()
                                        .text_color(theme.success)
                                        .child(format!("↑ {}", format_speed(bt_up))),
                                )
                            })
                            .child(if is_seeding {
                                format!("已上传 {}", format_bytes(bt_uploaded))
                            } else {
                                format!("剩余 {}", format_eta(task.eta_secs))
                            })
                        })
                        .when_some(task.error_message.as_deref(), |el, msg| {
                            el.child(
                                div()
                                    .text_color(theme.danger)
                                    .min_w_0()
                                    .max_w(px(420.0))
                                    .line_clamp(1)
                                    .truncate()
                                    .child(msg.lines().next().unwrap_or_default().to_owned()),
                            )
                        })
                        .when(task.status == TaskStatus::Complete, |el| {
                            el.child(
                                div()
                                    .max_w(px(360.0))
                                    .truncate()
                                    .child(task.dir.to_string_lossy().to_string()),
                            )
                        }),
                ),
        )
}

fn render_segment_progress_bar(
    task: &TaskSnapshot,
    fill_color: Hsla,
    cx: &App,
) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let track_bg = theme.muted;

    if let Some(total) = task.total_length
        && total > 0
        && task.segments.len() > 1
        && task.status != TaskStatus::Complete
    {
        let total_f = total as f32;
        let mut bar = div()
            .h_flex()
            .w_full()
            .h(px(7.0))
            .rounded(px(4.0))
            .bg(track_bg)
            .overflow_hidden()
            .gap(px(1.0));

        for seg in &task.segments {
            let seg_total = seg.total();
            if seg_total == 0 {
                continue;
            }
            let seg_weight = (seg_total as f32 / total_f).max(0.01);
            let seg_fill = (seg.completed() as f32 / seg_total as f32).clamp(0.0, 1.0);

            bar = bar.child(
                div()
                    .h_full()
                    .flex_basis(relative(seg_weight))
                    .flex_grow(1.0)
                    .bg(track_bg)
                    .overflow_hidden()
                    .child(div().h_full().w(relative(seg_fill)).bg(fill_color)),
            );
        }

        bar.into_any_element()
    } else {
        let pct = task.progress.clamp(0.0, 1.0);
        div()
            .w_full()
            .h(px(7.0))
            .rounded(px(4.0))
            .bg(track_bg)
            .overflow_hidden()
            .child(
                div()
                    .h_full()
                    .w(relative(pct))
                    .bg(fill_color)
                    .rounded(px(4.0)),
            )
            .into_any_element()
    }
}
