use crate::app_state::AppServices;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme, Icon, StyledExt, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use purrdl_core::TaskOptions;
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

pub fn open_new_task_dialog(window: &mut Window, cx: &mut App) {
    let cfg = cx.global::<AppServices>().ipc.get_config();
    let heuristic_max = cfg.heuristic_max_splits;

    let clipboard_url = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .map(|s| s.trim().to_string())
        .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
        .unwrap_or_default();

    let urls_input = cx.new(|cx| {
        let state = TextareaState::new(window, cx)
            .rows(3)
            .placeholder("每行粘贴一个 HTTP / HTTPS 下载链接...");
        if !clipboard_url.is_empty() {
            state.default_value(clipboard_url)
        } else {
            state
        }
    });

    let dir_input = cx.new(|cx| {
        InputState::new(window, cx)
            .default_value(cfg.download_dir.to_string_lossy().to_string())
            .placeholder("保存目录")
    });

    let filename_input = cx.new(|cx| {
        InputState::new(window, cx).placeholder("可选：自定义文件名（仅单条链接时生效）")
    });

    let splits_input = cx.new(|cx| {
        InputState::new(window, cx)
            .default_value(cfg.default_splits.to_string())
            .placeholder("1 ~ 32")
    });

    let referer_input = cx.new(|cx| {
        InputState::new(window, cx).placeholder("可选：Referer，例如 https://example.com/")
    });

    let heuristic_enabled: Entity<bool> = cx.new(|_| cfg.lazy_ramp_up);
    let error_msg: Entity<Option<String>> = cx.new(|_| None);
    let initial_focus = Rc::new(Cell::new(true));

    window.open_dialog(cx, move |dialog, window, cx| {
        if initial_focus.replace(false) {
            urls_input.focus_handle(cx).focus(window, cx);
        }

        let primary = cx.theme().primary;
        let muted_fg = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        let secondary = cx.theme().secondary;
        let border = cx.theme().border;
        let is_heuristic = *heuristic_enabled.read(cx);
        let current_err = error_msg.read(cx).clone();

        let u_in = urls_input.clone();
        let d_in = dir_input.clone();
        let f_in = filename_input.clone();
        let s_in = splits_input.clone();
        let r_in = referer_input.clone();
        let h_toggle = heuristic_enabled.clone();
        let h_submit = heuristic_enabled.clone();
        let err_entity = error_msg.clone();

        dialog
            .title("新建下载任务")
            .w(px(580.0))
            .overlay_closable(true)
            .child(
                div()
                    .v_flex()
                    .gap_3()
                    .pt_2()
                    .child(field_group(
                        "下载链接 (支持批量多行)",
                        Textarea::new(&urls_input),
                        cx,
                    ))
                    .child(field_group("保存目录", Input::new(&dir_input), cx))
                    .child(field_group("自定义文件名", Input::new(&filename_input), cx))
                    .child(
                        div()
                            .v_flex()
                            .gap_2()
                            .p_3()
                            .rounded(px(8.0))
                            .bg(secondary.opacity(0.45))
                            .border_1()
                            .border_color(border)
                            .child(
                                div()
                                    .h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                Icon::new(LucideIcon::Zap)
                                                    .size(px(14.0))
                                                    .text_color(if is_heuristic {
                                                        primary
                                                    } else {
                                                        muted_fg
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_medium()
                                                    .child("启发式自动并发（推荐）"),
                                            ),
                                    )
                                    .child(
                                        Switch::new("new-task-heuristic-switch")
                                            .checked(is_heuristic)
                                            .on_change(move |checked, _, cx| {
                                                let val = *checked;
                                                h_toggle.update(cx, |state, cx| {
                                                    *state = val;
                                                    cx.notify();
                                                });
                                            }),
                                    ),
                            )
                            .when(is_heuristic, |el| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .text_color(muted_fg)
                                        .child(format!(
                                            "自动按文件体积 + 站点历史画像 + 实时吞吐动态调优（上限 {heuristic_max} 线程），带宽饱和或遇到 429 自动刹车。"
                                        )),
                                )
                            })
                            .when(!is_heuristic, |el| {
                                el.child(field_group(
                                    "手动固定并发线程数 (1 ~ 32)",
                                    Input::new(&splits_input),
                                    cx,
                                ))
                            }),
                    )
                    .child(field_group("Referer（可选）", Input::new(&referer_input), cx))
                    .when_some(current_err, |el, msg| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(danger)
                                .px_2()
                                .py_1()
                                .rounded(px(6.0))
                                .bg(danger.opacity(0.12))
                                .child(msg),
                        )
                    }),
            )
            .footer(
                div()
                    .h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("cancel-new-task")
                            .ghost()
                            .label("取消")
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("submit-new-task")
                            .primary()
                            .label("开始下载")
                            .on_click(move |_, window, cx| {
                                let raw_urls = u_in.read(cx).value().to_string();
                                let lines: Vec<String> = raw_urls
                                    .lines()
                                    .map(|l| l.trim().to_string())
                                    .filter(|l| !l.is_empty())
                                    .collect();

                                if lines.is_empty() {
                                    err_entity.update(cx, |e, cx| {
                                        *e = Some("请输入至少一条有效的 HTTP / HTTPS 链接".into());
                                        cx.notify();
                                    });
                                    return;
                                }

                                let dir_str = d_in.read(cx).value().trim().to_string();
                                let custom_name = f_in.read(cx).value().trim().to_string();
                                let use_heuristic = *h_submit.read(cx);
                                let manual_splits = if use_heuristic {
                                    None
                                } else {
                                    s_in.read(cx)
                                        .value()
                                        .trim()
                                        .parse::<usize>()
                                        .ok()
                                        .map(|n| n.clamp(1, 32))
                                };
                                let referer = r_in.read(cx).value().trim().to_string();

                                let ipc = cx.global::<AppServices>().ipc.clone();
                                let multi = lines.len() > 1;
                                for line in lines {
                                    let opts = TaskOptions {
                                        dir: if dir_str.is_empty() {
                                            None
                                        } else {
                                            Some(PathBuf::from(&dir_str))
                                        },
                                        out: if !multi && !custom_name.is_empty() {
                                            Some(custom_name.clone())
                                        } else {
                                            None
                                        },
                                        splits: manual_splits,
                                        heuristic_override: Some(use_heuristic),
                                        referer: if referer.is_empty() {
                                            None
                                        } else {
                                            Some(referer.clone())
                                        },
                                        ..Default::default()
                                    };
                                    if let Err(err) = ipc.add_uri(vec![line], opts) {
                                        err_entity.update(cx, |e, cx| {
                                            *e = Some(format!("添加失败: {err}"));
                                            cx.notify();
                                        });
                                        return;
                                    }
                                }

                                window.close_dialog(cx);
                            }),
                    ),
            )
    });
}

fn field_group(label: &'static str, control: impl IntoElement, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .v_flex()
        .gap_1()
        .child(
            div()
                .text_xs()
                .font_medium()
                .text_color(theme.muted_foreground)
                .child(label),
        )
        .child(control)
}
