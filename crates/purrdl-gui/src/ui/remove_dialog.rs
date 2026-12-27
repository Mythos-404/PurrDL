use crate::app_state::AppServices;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme, StyledExt, WindowExt};
use gpui_kit::*;
use purrdl_core::TaskId;
use std::path::{Path, PathBuf};

pub fn open_remove_task_dialog(
    task_id: TaskId,
    filename: String,
    target_path: PathBuf,
    window: &mut Window,
    cx: &mut App,
) {
    let dir = target_path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let directory = format!("目标目录：{}", dir.display());
    let delete_files = cx.new(|_| false);

    window.open_dialog(cx, move |dialog, _, cx| {
        let theme = cx.theme();
        let checked = *delete_files.read(cx);
        let toggle = delete_files.clone();
        let submit = delete_files.clone();
        let task_id = task_id.clone();

        dialog
            .title("移除下载任务")
            .w(px(480.0))
            .child(
                div()
                    .v_flex()
                    .gap_3()
                    .pt_2()
                    .child(
                        div()
                            .v_flex()
                            .gap_1()
                            .child(div().text_sm().font_semibold().child(filename.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(directory.clone()),
                            ),
                    )
                    .child(
                        div()
                            .v_flex()
                            .gap_2()
                            .p_3()
                            .rounded(px(8.0))
                            .bg(if checked {
                                theme.danger.opacity(0.10)
                            } else {
                                theme.secondary.opacity(0.45)
                            })
                            .child(
                                Switch::new("remove-delete-files")
                                    .label("同时删除本地已下载的数据文件")
                                    .color(theme.danger)
                                    .checked(checked)
                                    .on_change(move |checked, _, cx| toggle.write(cx, *checked)),
                            )
                            .child(if checked {
                                div()
                                    .text_xs()
                                    .text_color(theme.danger)
                                    .child("将永久删除磁盘上的目标文件与临时文件，不可恢复")
                            } else {
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("保留目标文件，未完成任务的临时文件仍会被清理")
                            }),
                    ),
            )
            .footer(
                div()
                    .h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("cancel-remove-task")
                            .ghost()
                            .label("取消")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("confirm-remove-task")
                            .danger()
                            .label("确认移除")
                            .on_click(move |_, window, cx| {
                                let delete_files = *submit.read(cx);
                                let result = cx
                                    .global::<AppServices>()
                                    .ipc
                                    .remove(&task_id, delete_files);
                                window.close_dialog(cx);
                                if let Err(err) = result {
                                    window.push_notification(
                                        Notification::error(format!("移除任务失败：{err}")),
                                        cx,
                                    );
                                }
                            }),
                    ),
            )
    });
}
