use super::fields::{directory_input, field, parse_kbps};
use crate::app_state::AppServices;
use crate::format::format_bytes;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme, Icon, Sizable, StyledExt, WindowExt};
use gpui_kit::http_client::http::{HeaderName, HeaderValue};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use purrdl_core::bt::is_magnet_url;
use purrdl_core::{ChecksumSpec, TaskOptions, TorrentPreview, preview_torrent_bytes};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_TORRENT_FILE_BYTES: usize = 16 * 1024 * 1024;

fn is_torrent_path(line: &str) -> bool {
    let path = Path::new(line.trim());
    path.is_absolute()
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("torrent"))
}

pub(super) fn read_torrent(path: &Path) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| {
            file.take(MAX_TORRENT_FILE_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|err| format!("读取种子文件失败: {err}"))?;
    if bytes.len() > MAX_TORRENT_FILE_BYTES {
        return Err("种子文件超过 16 MiB 限制".into());
    }
    Ok(bytes)
}

pub(super) fn clipboard_targets(cx: &App) -> Vec<String> {
    let text = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    text.lines()
        .map(str::trim)
        .filter(|s| {
            is_magnet_url(s)
                || s.get(..7)
                    .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
                || s.get(..8)
                    .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
        })
        .map(str::to_owned)
        .collect()
}

fn parse_headers(raw: &str, cookie: &str) -> Result<BTreeMap<String, String>, String> {
    let mut headers = BTreeMap::new();
    for (i, line) in raw.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let invalid = || format!("第 {} 行请求头无效，请使用 Name: Value", i + 1);
        let (name, value) = line.split_once(':').ok_or_else(invalid)?;
        let (name, value) = (name.trim(), value.trim());
        HeaderName::from_bytes(name.as_bytes()).map_err(|_| invalid())?;
        HeaderValue::from_str(value).map_err(|_| invalid())?;
        headers.insert(name.to_owned(), value.to_owned());
    }
    if !cookie.trim().is_empty() {
        HeaderValue::from_str(cookie.trim()).map_err(|_| "Cookie 值无效")?;
        headers.retain(|key, _| !key.eq_ignore_ascii_case("cookie"));
        headers.insert("Cookie".into(), cookie.trim().to_owned());
    }
    Ok(headers)
}

struct SelectedTorrent {
    bytes: Vec<u8>,
    preview: TorrentPreview,
    checked: Vec<bool>,
}

impl SelectedTorrent {
    fn load(path: &Path) -> Result<Self, String> {
        let bytes = read_torrent(path)?;
        let preview = preview_torrent_bytes(&bytes).map_err(|e| format!("种子预览失败：{e}"))?;
        let checked = vec![true; preview.files.len()];
        Ok(Self {
            bytes,
            preview,
            checked,
        })
    }

    fn selected_files(&self) -> Result<Option<Vec<usize>>, String> {
        // An empty list means *all* to the engine. Never submit an empty selection.
        if !self.checked.iter().any(|&v| v) {
            return Err(format!("请为「{}」至少选择一个文件", self.preview.name));
        }
        if self.checked.iter().all(|&v| v) {
            return Ok(None);
        }
        Ok(Some(
            self.preview
                .files
                .iter()
                .zip(&self.checked)
                .filter_map(|(file, &yes)| yes.then_some(file.index))
                .collect(),
        ))
    }
}

struct NewTaskForm {
    urls: Entity<TextareaState>,
    dir: Entity<InputState>,
    default_dir: PathBuf,
    filename: Entity<InputState>,
    splits: Entity<InputState>,
    heuristic: bool,
    heuristic_max: usize,
    referer: Entity<InputState>,
    cookie: Entity<InputState>,
    user_agent: Entity<InputState>,
    headers: Entity<TextareaState>,
    limit: Entity<InputState>,
    proxy: Entity<InputState>,
    no_proxy: bool,
    checksum: Entity<InputState>,
    pause: bool,
    advanced: bool,
    torrents: Vec<SelectedTorrent>,
    loading: usize,
    error: Option<String>,
}

pub fn open_new_task_dialog(window: &mut Window, cx: &mut App) {
    open_new_task_dialog_with_targets(Vec::new(), window, cx);
}

pub fn open_new_task_dialog_with_targets(
    initial_targets: Vec<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let targets = if initial_targets.is_empty() {
        clipboard_targets(cx)
    } else {
        initial_targets
    };
    let (paths, urls): (Vec<_>, Vec<_>) = targets.into_iter().partition(|s| is_torrent_path(s));
    let form = cx.new(|cx| NewTaskForm::new(urls.join("\n"), window, cx));
    form.update(cx, |state, cx| {
        for path in paths {
            state.load_torrent(path.into(), cx);
        }
    });
    let initial_focus = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if initial_focus.replace(false) {
            form.read(cx).urls.focus_handle(cx).focus(window, cx);
        }
        let state = form.read(cx);
        let submit = form.clone();
        dialog
            .title("新建下载任务")
            .w(px(600.0))
            .child(form.clone())
            .footer(
                div()
                    .h_flex()
                    .w_full()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .when_some(state.error.clone(), |el, err| {
                        el.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(cx.theme().danger)
                                .child(err),
                        )
                    })
                    .child(
                        Button::new("cancel-new-task")
                            .ghost()
                            .label("取消")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("submit-new-task")
                            .primary()
                            .label(if state.pause {
                                "添加到队列"
                            } else {
                                "开始下载"
                            })
                            .on_click(move |_, window, cx| {
                                let result = submit.update(cx, |form, cx| form.submit(window, cx));
                                match result {
                                    Ok(()) => window.close_dialog(cx),
                                    Err(err) => submit.update(cx, |form, cx| {
                                        form.error = Some(err);
                                        cx.notify();
                                    }),
                                }
                            }),
                    ),
            )
    });
}

impl NewTaskForm {
    fn new(initial: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cfg = cx.global::<AppServices>().ipc.get_config();
        let urls = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(3)
                .placeholder("每行一个 HTTP / HTTPS 或 magnet:? 磁力链接...")
                .default_value(initial)
        });
        let checksum = cx.new(|cx| {
            InputState::new(window, cx).placeholder("sha-256=... / md5=... / 纯十六进制")
        });
        cx.subscribe(&urls, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.error = None;
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(&checksum, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.error = None;
                cx.notify();
            }
        })
        .detach();
        Self {
            urls,
            dir: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(cfg.download_dir.to_string_lossy().into_owned())
            }),
            default_dir: cfg.download_dir,
            filename: cx
                .new(|cx| InputState::new(window, cx).placeholder("可选，仅单条链接时生效")),
            splits: cx.new(|cx| {
                InputState::new(window, cx).default_value(cfg.default_splits.to_string())
            }),
            heuristic: cfg.lazy_ramp_up,
            heuristic_max: cfg.heuristic_max_splits,
            referer: cx.new(|cx| InputState::new(window, cx).placeholder("https://example.com/")),
            cookie: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("name=value; …")
            }),
            user_agent: cx.new(|cx| InputState::new(window, cx).placeholder("留空跟随全局设置")),
            headers: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(3)
                    .placeholder("每行一个 Name: Value")
            }),
            limit: cx.new(|cx| InputState::new(window, cx).placeholder("留空跟随默认，0 不限速")),
            proxy: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("留空跟随全局代理，如 http://127.0.0.1:7890")
            }),
            no_proxy: false,
            checksum,
            pause: false,
            advanced: false,
            torrents: Vec::new(),
            loading: 0,
            error: None,
        }
    }

    fn load_torrent(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.loading += 1;
        self.error = None;
        cx.notify();
        cx.spawn(async move |weak, cx| {
            let result = cx
                .background_spawn(async move { SelectedTorrent::load(&path) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.loading -= 1;
                match result {
                    Ok(torrent) => this.torrents.push(torrent),
                    Err(err) => this.error = Some(err),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn checksum(&self, cx: &App) -> Result<Option<ChecksumSpec>, String> {
        let raw = self.checksum.read(cx).value();
        if raw.trim().is_empty() {
            return Ok(None);
        }
        ChecksumSpec::parse(&raw)
            .map(Some)
            .map_err(|e| format!("哈希校验值无效：{e}"))
    }

    fn http_options(
        &self,
        common: &TaskOptions,
        single: bool,
        cx: &App,
    ) -> Result<TaskOptions, String> {
        let optional = |field: &Entity<InputState>| {
            let value = field.read(cx).value().trim().to_owned();
            (!value.is_empty()).then_some(value)
        };
        let splits = if self.heuristic {
            None
        } else {
            Some(
                self.splits
                    .read(cx)
                    .value()
                    .trim()
                    .parse::<usize>()
                    .ok()
                    .filter(|n| (1..=32).contains(n))
                    .ok_or("固定线程数请输入 1 至 32 的整数")?,
            )
        };
        Ok(TaskOptions {
            out: if single {
                optional(&self.filename)
            } else {
                None
            },
            splits,
            heuristic_override: Some(self.heuristic),
            referer: optional(&self.referer),
            headers: parse_headers(
                &self.headers.read(cx).value(),
                &self.cookie.read(cx).value(),
            )?,
            user_agent: optional(&self.user_agent),
            no_proxy: self.no_proxy,
            proxy: if self.no_proxy {
                None
            } else {
                optional(&self.proxy)
            },
            checksum: self.checksum(cx)?,
            ..common.clone()
        })
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        if self.loading != 0 {
            return Err("正在读取种子，请稍候".into());
        }
        let raw = self.urls.read(cx).value();
        let (paths, lines): (Vec<_>, Vec<_>) = raw
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .partition(|s| is_torrent_path(s));
        if !paths.is_empty() {
            self.urls
                .update(cx, |s, cx| s.set_value(lines.join("\n"), window, cx));
            for path in paths {
                self.load_torrent(path.into(), cx);
            }
            return Err("请确认种子文件清单后再添加".into());
        }
        if lines.is_empty() && self.torrents.is_empty() {
            return Err("请输入有效的下载链接或选择 .torrent 文件".into());
        }
        let dir = PathBuf::from(self.dir.read(cx).value().trim());
        let limit = self.limit.read(cx).value();
        let common = TaskOptions {
            // Inheriting the default lets the engine route each filename through its category rules.
            dir: (!dir.as_os_str().is_empty() && dir != self.default_dir).then_some(dir),
            pause_on_add: self.pause,
            max_download_limit: if limit.trim().is_empty() {
                None
            } else {
                Some(parse_kbps(&limit)?)
            },
            ..Default::default()
        };
        let http = if lines.iter().any(|s| !is_magnet_url(s)) {
            self.http_options(&common, lines.len() == 1, cx)?
        } else {
            common.clone()
        };
        let selections = self
            .torrents
            .iter()
            .map(SelectedTorrent::selected_files)
            .collect::<Result<Vec<_>, _>>()?;
        let ipc = cx.global::<AppServices>().ipc.clone();
        // Retire successful items, so retrying a partial batch never queues them twice.
        for selected_files in selections {
            let opts = TaskOptions {
                selected_files,
                ..common.clone()
            };
            ipc.add_torrent(&self.torrents[0].bytes, opts)
                .map_err(|e| format!("添加种子失败：{e}"))?;
            self.torrents.remove(0);
        }
        for (i, &line) in lines.iter().enumerate() {
            let opts = if is_magnet_url(line) { &common } else { &http };
            if let Err(err) = ipc.add_uri(vec![line.into()], opts.clone()) {
                self.urls
                    .update(cx, |s, cx| s.set_value(lines[i..].join("\n"), window, cx));
                return Err(format!("添加失败：{err}"));
            }
        }
        Ok(())
    }

    fn render_torrent(
        &self,
        n: usize,
        torrent: &SelectedTorrent,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let preview = &torrent.preview;
        let count = preview.files.len();
        let selected = torrent.checked.iter().filter(|&&v| v).count();
        let bytes: u64 = preview
            .files
            .iter()
            .zip(&torrent.checked)
            .filter_map(|(file, &yes)| yes.then_some(file.length))
            .sum();
        let muted = cx.theme().muted_foreground;
        div()
            .id(("torrent-preview", n))
            .v_flex()
            .gap_2()
            .p_3()
            .rounded(px(8.0))
            .bg(cx.theme().secondary.opacity(0.45))
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_semibold()
                            .child(preview.name.clone()),
                    )
                    .child(div().text_xs().text_color(muted).child(format!(
                        "{} · {count} 个文件",
                        format_bytes(preview.total_length)
                    )))
                    .child(
                        Button::new("clear-torrent-file")
                            .ghost()
                            .small()
                            .icon(Icon::new(LucideIcon::CircleX))
                            .label("清除")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.torrents.remove(n);
                                this.error = None;
                                cx.notify();
                            })),
                    ),
            )
            .when(count > 1, |el| {
                el.child(
                    div()
                        .h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(if selected == 0 {
                                    cx.theme().danger
                                } else {
                                    cx.theme().primary
                                })
                                .child(format!(
                                    "已选 {selected} / {count} 个文件（共 {}）",
                                    format_bytes(bytes)
                                )),
                        )
                        .child(Button::new("all").small().ghost().label("全选").on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.torrents[n].checked.fill(true);
                                this.error = None;
                                cx.notify();
                            }),
                        ))
                        .child(
                            Button::new("invert")
                                .small()
                                .ghost()
                                .label("反选")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    for yes in &mut this.torrents[n].checked {
                                        *yes = !*yes;
                                    }
                                    this.error = None;
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .id("torrent-file-list")
                        .v_flex()
                        .gap_2()
                        .max_h(px(180.0))
                        .overflow_y_scroll()
                        .children(preview.files.iter().enumerate().map(|(i, file)| {
                            div()
                                .h_flex()
                                .items_center()
                                .flex_shrink_0()
                                .gap_2()
                                .child(
                                    div().flex_1().min_w_0().child(
                                        Checkbox::new(("file", i))
                                            .checked(torrent.checked[i])
                                            .label(file.rel_path.clone())
                                            .tooltip(file.rel_path.clone())
                                            .on_change(cx.listener(move |this, yes, _, cx| {
                                                this.torrents[n].checked[i] = *yes;
                                                this.error = None;
                                                cx.notify();
                                            })),
                                    ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(format_bytes(file.length)),
                                )
                        })),
                )
            })
    }

    fn render_advanced(&self, http: bool, cx: &Context<Self>) -> Div {
        div()
            .v_flex()
            .gap_3()
            .p_3()
            .rounded(px(8.0))
            .bg(cx.theme().secondary.opacity(0.4))
            .when(http, |el| {
                el.child(field("Cookie", Input::new(&self.cookie), cx))
                    .child(field("User-Agent", Input::new(&self.user_agent), cx))
                    .child(field(
                        "额外请求头 Headers",
                        Textarea::new(&self.headers),
                        cx,
                    ))
                    .child(
                        Switch::new("no-proxy")
                            .label("直连（绕过全局与系统代理）")
                            .checked(self.no_proxy)
                            .on_change(cx.listener(|this, yes, _, cx| {
                                this.no_proxy = *yes;
                                cx.notify();
                            })),
                    )
                    .when(!self.no_proxy, |el| {
                        el.child(field("单任务代理 Proxy", Input::new(&self.proxy), cx))
                    })
                    .child(field("哈希校验 Checksum", Input::new(&self.checksum), cx))
                    .when_some(self.checksum(cx).err(), |el, err| {
                        el.child(div().text_xs().text_color(cx.theme().danger).child(err))
                    })
            })
            .child(field("单任务限速 (KB/s)", Input::new(&self.limit), cx))
            .child(
                Switch::new("pause-on-add")
                    .label("添加后暂停（仅入队不立即下载）")
                    .checked(self.pause)
                    .on_change(cx.listener(|this, yes, _, cx| {
                        this.pause = *yes;
                        cx.notify();
                    })),
            )
    }
}

impl Render for NewTaskForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let raw = self.urls.read(cx).value();
        let http = (raw.trim().is_empty() && self.torrents.is_empty())
            || raw.lines().any(|line| {
                !line.trim().is_empty() && !is_magnet_url(line) && !is_torrent_path(line)
            });
        let muted = cx.theme().muted_foreground;
        div()
            .v_flex()
            .w_full()
            .flex_shrink_0()
            .gap_2()
            .pt_2()
            .child(field(
                "下载链接（支持批量 HTTP / HTTPS 或 magnet:? 磁力链）",
                Textarea::new(&self.urls),
                cx,
            ))
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(if self.loading > 0 {
                                "正在读取种子…"
                            } else {
                                "或从本地打开 .torrent 种子文件"
                            }),
                    )
                    .child(
                        Button::new("pick-torrent-file")
                            .ghost()
                            .small()
                            .icon(Icon::new(LucideIcon::FolderOpen))
                            .label("选择 .torrent")
                            .on_click(cx.listener(|this, _, _, cx| {
                                #[cfg(windows)]
                                if let Some(path) = crate::win32_window::pick_torrent_file() {
                                    this.load_torrent(path, cx);
                                }
                                #[cfg(not(windows))]
                                {
                                    this.error =
                                        Some("请粘贴种子绝对路径或将文件拖入主窗口".into());
                                    cx.notify();
                                }
                            })),
                    ),
            )
            .children(
                self.torrents
                    .iter()
                    .enumerate()
                    .map(|(i, torrent)| self.render_torrent(i, torrent, cx)),
            )
            .child(field("保存目录", directory_input(&self.dir), cx))
            .when(http, |el| {
                el.child(
                    div()
                        .h_flex()
                        .gap_3()
                        .w_full()
                        .child(field("自定义文件名", Input::new(&self.filename), cx).flex_1())
                        .child(field("Referer（可选）", Input::new(&self.referer), cx).flex_1()),
                )
                .child(
                    Switch::new("new-task-heuristic-switch")
                        .label("启发式自动并发（推荐）")
                        .checked(self.heuristic)
                        .on_change(cx.listener(|this, yes, _, cx| {
                            this.heuristic = *yes;
                            cx.notify();
                        })),
                )
                .when(self.heuristic, |el| {
                    el.child(div().text_xs().text_color(muted).child(format!(
                        "按文件大小、站点画像与实时吞吐自动调优（上限 {} 线程）",
                        self.heuristic_max
                    )))
                })
                .when(!self.heuristic, |el| {
                    el.child(field(
                        "手动固定并发线程数 (1 ~ 32)",
                        Input::new(&self.splits),
                        cx,
                    ))
                })
            })
            .when(!http, |el| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child("BitTorrent / 磁力任务按需启动内置引擎，空闲时自动释放内存。"),
                )
            })
            .child(
                Button::new("advanced-options")
                    .ghost()
                    .small()
                    .label(if self.advanced {
                        "收起高级选项"
                    } else if http {
                        "展开高级选项 (请求头 / Cookie / 代理 / 限速 / 哈希校验)"
                    } else {
                        "展开高级选项 (限速 / 添加后暂停)"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.advanced = !this.advanced;
                        cx.notify();
                    })),
            )
            .when(self.advanced, |el| el.child(self.render_advanced(http, cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::{SelectedTorrent, parse_headers};
    use purrdl_core::{TorrentFileEntry, TorrentPreview};

    #[test]
    fn extra_header_values_keep_colons_and_cookie_has_precedence() {
        let headers =
            parse_headers("X-Url: https://example.com:443\ncookie: old", "sid=1").unwrap();
        assert_eq!(headers.len(), 2);
        assert_eq!(headers["X-Url"], "https://example.com:443");
        assert_eq!(headers["Cookie"], "sid=1");
        assert!(parse_headers("no colon", "").is_err());
        assert!(parse_headers("bad name: value", "").is_err());
    }

    #[test]
    fn subset_uses_one_based_indices_and_empty_never_means_all() {
        let mut torrent = SelectedTorrent {
            bytes: vec![],
            preview: TorrentPreview {
                name: "test".into(),
                total_length: 3,
                info_hash: String::new(),
                files: (1..=3)
                    .map(|index| TorrentFileEntry {
                        index,
                        rel_path: index.to_string(),
                        length: 1,
                    })
                    .collect(),
            },
            checked: vec![true; 3],
        };
        assert_eq!(torrent.selected_files().unwrap(), None);
        torrent.checked[1] = false;
        assert_eq!(torrent.selected_files().unwrap(), Some(vec![1, 3]));
        torrent.checked.fill(false);
        assert!(torrent.selected_files().is_err());
    }
}
