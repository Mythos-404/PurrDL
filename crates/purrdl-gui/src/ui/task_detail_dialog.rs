use super::PurrAppView;
use super::fields::{field, format_kbps, parse_kbps, section_card};
use crate::app_state::AppServices;
use crate::format::{format_bytes, format_speed};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme, Icon, Sizable, StyledExt, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use purrdl_core::{AppConfig, TaskId, TaskKind, TaskOptions, TaskSnapshot, TaskStatus};
use std::time::Duration;

pub(super) fn open_task_detail_dialog(id: TaskId, window: &mut Window, cx: &mut App) {
    let Some((_, view)) = cx.global::<AppServices>().window() else {
        return;
    };
    let Some(task) = view
        .read(cx)
        .snapshot
        .tasks
        .iter()
        .find(|task| task.id == id)
    else {
        return;
    };
    let limit = format_kbps(task.options.max_download_limit.unwrap_or_default());
    let detail = cx.new(|cx: &mut Context<TaskDetail>| {
        // Follow the same full snapshots and incremental ticks as the task list. Do not
        // poll IPC or recreate the inputs as progress changes underneath an edit.
        cx.observe(&view, |_, _, cx| cx.notify()).detach();
        TaskDetail {
            view,
            id,
            limit: cx.new(|cx| InputState::new(window, cx).default_value(limit)),
            mirror: cx.new(|cx| {
                InputState::new(window, cx).placeholder("https://mirror.example.com/file")
            }),
            refresh: cx
                .new(|cx| InputState::new(window, cx).placeholder("粘贴同一文件的新下载地址")),
            etag: None,
            probing: false,
        }
    });
    window.open_dialog(cx, move |dialog, _, _| {
        dialog.title("任务详情").w(px(640.0)).child(detail.clone())
    });
}

struct TaskDetail {
    view: Entity<PurrAppView>,
    id: TaskId,
    limit: Entity<InputState>,
    mirror: Entity<InputState>,
    refresh: Entity<InputState>,
    etag: Option<(String, String)>,
    probing: bool,
}

fn report(result: Result<(), String>, success: &str, window: &mut Window, cx: &mut App) {
    let note = match result {
        Ok(()) => Notification::success(success.to_owned()),
        Err(err) => Notification::error(err),
    };
    window.push_notification(note, cx);
}

fn copy_btn(label: &'static str, text: String) -> Button {
    Button::new(label)
        .ghost()
        .small()
        .icon(Icon::new(LucideIcon::Copy))
        .label(label)
        .on_click(move |_, window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            window.push_notification(Notification::success("已复制到剪贴板"), cx);
        })
}

fn info(label: &'static str, value: impl IntoElement, cx: &App) -> Div {
    div()
        .h_flex()
        .w_full()
        .items_start()
        .gap_2()
        .text_sm()
        .child(
            div()
                .w(px(78.0))
                .flex_shrink_0()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(div().flex_1().min_w_0().whitespace_normal().child(value))
}

fn badge(text: impl IntoElement, color: Hsla) -> Div {
    div()
        .text_xs()
        .flex_shrink_0()
        .px_2()
        .py(px(2.0))
        .rounded(px(99.0))
        .bg(color.opacity(0.14))
        .text_color(color)
        .child(text)
}

impl TaskDetail {
    fn task<'a>(&self, cx: &'a App) -> Option<&'a TaskSnapshot> {
        self.view
            .read(cx)
            .snapshot
            .tasks
            .iter()
            .find(|task| task.id == self.id)
    }

    fn overview(&self, task: &TaskSnapshot, cx: &Context<Self>) -> Div {
        let status = match task.status {
            TaskStatus::Active if task.bt.as_ref().is_some_and(|b| b.seeding) => "做种中",
            TaskStatus::Active => "下载中",
            TaskStatus::Waiting => "等待中",
            TaskStatus::Paused => "已暂停",
            TaskStatus::Complete => "已完成",
            TaskStatus::Error => "失败",
            TaskStatus::Removed => "已移除",
        };
        let total = task
            .total_length
            .map(format_bytes)
            .unwrap_or_else(|| "大小未知".into());
        let upload = task.bt.as_ref().map_or(0, |bt| bt.upload_speed);
        let (verification, color) = match task.checksum_verified {
            _ if task.verifying => ("校验中...", cx.theme().primary),
            Some(true) => ("校验通过", cx.theme().success),
            Some(false) => ("校验失败", cx.theme().danger),
            None if task.options.checksum.is_some() => ("等待校验", cx.theme().warning),
            None => ("未设置", cx.theme().muted_foreground),
        };
        let mut card = section_card("概览信息", cx)
            .gap_2()
            .child(info("状态", status, cx))
            .child(info("文件名", task.filename.clone(), cx))
            .child(info("保存路径", task.target_path.display().to_string(), cx))
            .child(info(
                "大小与进度",
                format!(
                    "{} / {total}  ·  {:.1}%",
                    format_bytes(task.completed_length),
                    task.progress * 100.0
                ),
                cx,
            ))
            .child(info(
                "速度",
                format!(
                    "↓ {}    ↑ {}",
                    format_speed(task.download_speed),
                    format_speed(upload)
                ),
                cx,
            ))
            .child(info(
                "连接与重试",
                format!(
                    "{} 个连接  ·  已重试 {} 次",
                    task.connections, task.retry_count
                ),
                cx,
            ))
            .child(info(
                "哈希校验",
                div()
                    .h_flex()
                    .gap_2()
                    .child(badge(verification, color))
                    .when_some(task.options.checksum.as_ref(), |el, spec| {
                        el.child(
                            div()
                                .text_xs()
                                .flex_1()
                                .min_w_0()
                                .child(spec.to_aria2_string()),
                        )
                    }),
                cx,
            ));
        if task.kind == TaskKind::Http {
            let etag = self
                .etag
                .as_ref()
                .filter(|(url, _)| task.urls.first() == Some(url))
                .map(|(_, value)| value.clone());
            card = card
                .child(info(
                    "Range",
                    if task.supports_range {
                        "支持断点续传"
                    } else {
                        "不支持或尚未探测"
                    },
                    cx,
                ))
                .child(info(
                    "ETag",
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .when_some(etag, |el, value| {
                            el.child(div().flex_1().min_w_0().text_xs().child(value))
                        })
                        .child(
                            Button::new("query-etag")
                                .small()
                                .ghost()
                                .label(if self.probing {
                                    "查询中…"
                                } else {
                                    "查询当前 ETag"
                                })
                                .tooltip("向主下载地址请求最新元数据；不修改已保存的续传记录")
                                .on_click(cx.listener(|this, _, _, cx| this.query_etag(cx))),
                        ),
                    cx,
                ));
        } else if let Some(bt) = &task.bt {
            card = card
                .child(info(
                    "InfoHash",
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .child(bt.info_hash.clone()),
                        )
                        .child(copy_btn("复制 InfoHash", bt.info_hash.clone())),
                    cx,
                ))
                .child(info(
                    "BT 节点",
                    format!(
                        "做种者 {}  ·  Peers {}  ·  已上传 {}",
                        bt.seeders,
                        bt.peers_live,
                        format_bytes(bt.uploaded_bytes)
                    ),
                    cx,
                ));
        }
        if let Some(err) = &task.error_message {
            card = card.child(
                div()
                    .v_flex()
                    .gap_1()
                    .p_2()
                    .rounded(px(6.0))
                    .bg(cx.theme().danger.opacity(0.08))
                    .child(
                        div()
                            .h_flex()
                            .justify_between()
                            .items_center()
                            .text_sm()
                            .child("错误信息")
                            .child(copy_btn("复制错误", err.clone())),
                    )
                    .child(
                        div()
                            .w_full()
                            .whitespace_normal()
                            .text_sm()
                            .text_color(cx.theme().danger)
                            .child(err.clone()),
                    ),
            );
        }
        card
    }

    fn query_etag(&mut self, cx: &mut Context<Self>) {
        if self.probing {
            return;
        }
        let Some(task) = self.task(cx) else { return };
        let Some(url) = task.urls.first().cloned() else {
            return;
        };
        let options = task.options.clone();
        let config = self.view.read(cx).snapshot.config.clone();
        self.probing = true;
        cx.notify();
        cx.spawn(async move |weak, cx| {
            let (url, value) = cx
                .background_spawn(async move {
                    let value = current_etag(&url, &options, &config)
                        .unwrap_or_else(|e| format!("查询失败：{e}"));
                    (url, value)
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.etag = Some((url, value));
                this.probing = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn controls(&self, task: &TaskSnapshot, cx: &Context<Self>) -> Div {
        let mut card = section_card("单任务限速与队列调整", cx).child(field(
            "下载限速 (KB/s，0 = 跟随默认/不限速)",
            div()
                .h_flex()
                .gap_2()
                .items_center()
                .child(div().flex_1().child(Input::new(&self.limit)))
                .child(
                    Button::new("apply-task-limit")
                        .small()
                        .primary()
                        .label("应用限速")
                        .on_click(cx.listener(|this, _, window, cx| {
                            let result =
                                parse_kbps(&this.limit.read(cx).value()).and_then(|limit| {
                                    cx.global::<AppServices>().ipc.update_task_options(
                                        &this.id,
                                        Some(limit),
                                        None,
                                    )
                                });
                            report(result, "任务限速已更新", window, cx);
                        })),
                ),
            cx,
        ));
        if matches!(task.status, TaskStatus::Waiting | TaskStatus::Paused) {
            let buttons = [
                ("置顶优先", 0, "set"),
                ("上移", -1, "cur"),
                ("下移", 1, "cur"),
            ]
            .into_iter()
            .map(|(label, pos, how)| {
                Button::new(label)
                    .small()
                    .ghost()
                    .label(label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let note = match cx
                            .global::<AppServices>()
                            .ipc
                            .change_position(&this.id, pos, how)
                        {
                            Ok(idx) => Notification::success(format!("当前队列第 {} 位", idx + 1)),
                            Err(err) => Notification::error(err),
                        };
                        window.push_notification(note, cx);
                    }))
            });
            card = card.child(div().h_flex().gap_2().children(buttons));
        }
        card
    }

    fn mirrors(&self, task: &TaskSnapshot, cx: &Context<Self>) -> Div {
        let rows = task.mirrors.iter().enumerate().map(|(i, m)| {
            let url = m.url.clone();
            div()
                .v_flex()
                .gap_1()
                .p_2()
                .rounded(px(6.0))
                .bg(cx.theme().background)
                .child(
                    div()
                        .w_full()
                        .whitespace_normal()
                        .text_sm()
                        .child(url.clone()),
                )
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!(
                            "↓ {}  ·  {} 个线程  ·  已下载 {}",
                            format_speed(m.ewma_bps),
                            m.active_workers,
                            format_bytes(m.total_bytes)
                        ))
                        .when(m.in_cooldown || m.consecutive_failures > 0, |el| {
                            let label = if m.in_cooldown { "冷却中" } else { "失败" };
                            el.child(badge(
                                format!("{label} · {} 次", m.consecutive_failures),
                                cx.theme().warning,
                            ))
                        })
                        .when(task.mirrors.len() > 1, |el| {
                            el.child(div().flex_1()).child(
                                Button::new(("remove-mirror", i))
                                    .small()
                                    .ghost()
                                    .icon(Icon::new(LucideIcon::Trash))
                                    .tooltip("移除镜像源")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let result = cx.global::<AppServices>().ipc.change_uris(
                                            &this.id,
                                            vec![url.clone()],
                                            vec![],
                                        );
                                        report(result, "镜像源已移除", window, cx);
                                    })),
                            )
                        }),
                )
        });
        section_card("多镜像源实时状态", cx)
            .children(rows)
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().child(Input::new(&self.mirror)))
                    .child(
                        Button::new("add-mirror")
                            .small()
                            .label("添加镜像源")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let url = this.mirror.read(cx).value().trim().to_owned();
                                let result = cx.global::<AppServices>().ipc.change_uris(
                                    &this.id,
                                    vec![],
                                    vec![url],
                                );
                                if result.is_ok() {
                                    this.mirror.update(cx, |s, cx| s.clean(window, cx));
                                }
                                report(result, "镜像源已添加", window, cx);
                            })),
                    ),
            )
            .when(
                matches!(task.status, TaskStatus::Paused | TaskStatus::Error),
                |el| {
                    el.child(field(
                        "刷新过期直链（保留已下载分片进度续传）",
                        Input::new(&self.refresh),
                        cx,
                    ))
                    .child(
                        div().h_flex().justify_end().child(
                            Button::new("refresh-task-url")
                                .small()
                                .primary()
                                .label("更新链接并继续下载")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let url = this.refresh.read(cx).value().trim().to_owned();
                                    let ipc = &cx.global::<AppServices>().ipc;
                                    let result = ipc
                                        .refresh_task_url(&this.id, vec![url])
                                        .and_then(|()| ipc.unpause(&this.id));
                                    if result.is_ok() {
                                        this.refresh.update(cx, |s, cx| s.clean(window, cx));
                                    }
                                    report(result, "链接已更新，任务已恢复", window, cx);
                                })),
                        ),
                    )
                },
            )
    }

    fn files(&self, count: usize, cx: &Context<Self>) -> Div {
        let detail = cx.entity();
        let list = uniform_list("bt-files", count, move |range, _, cx| {
            let Some(task) = detail.read(cx).task(cx) else {
                return Vec::new();
            };
            range
                .filter_map(|i| task.files.get(i))
                .map(|file| {
                    div()
                        .h_flex()
                        .items_center()
                        .w_full()
                        .h(px(34.0))
                        .gap_2()
                        .text_xs()
                        .child(format!("#{}", file.index))
                        .child(if file.selected {
                            badge("已选", cx.theme().success)
                        } else {
                            badge("未选", cx.theme().muted_foreground)
                        })
                        .child(div().flex_1().min_w_0().truncate().child(file.path.clone()))
                        .child(format!(
                            "{} / {}",
                            format_bytes(file.completed_length),
                            format_bytes(file.length)
                        ))
                })
                .collect()
        })
        .w_full()
        .h(px(count.min(6) as f32 * 34.0));
        section_card("种子文件清单", cx).child(list)
    }
}

impl Render for TaskDetail {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = div().v_flex().w_full().flex_shrink_0().gap_3().pt_2();
        let Some(task) = self.task(cx) else {
            return body.child("任务已移除");
        };
        body.child(self.overview(task, cx))
            .child(self.controls(task, cx))
            .when(task.kind == TaskKind::Http, |el| {
                el.child(self.mirrors(task, cx))
            })
            .when(
                task.kind == TaskKind::BitTorrent && !task.files.is_empty(),
                |el| el.child(self.files(task.files.len(), cx)),
            )
    }
}

// A TaskSnapshot intentionally has no persisted ETag. Probe only on explicit request,
// using the same proxy, headers and range request as the worker, never during render.
fn current_etag(url: &str, options: &TaskOptions, config: &AppConfig) -> Result<String, String> {
    use purrdl_core::worker::{build_http_client, probe_url};
    let timeout = Duration::from_secs(10);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(async {
        let client =
            build_http_client(options, config, false, timeout).map_err(|e| e.to_string())?;
        let probe = tokio::time::timeout(timeout, probe_url(&client, url, options))
            .await
            .map_err(|_| "请求超时")?
            .map_err(|e| e.to_string())?;
        Ok(probe.etag.unwrap_or_else(|| "服务器未返回 ETag".into()))
    })
}
