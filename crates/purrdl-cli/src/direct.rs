use crate::cli::DownloadArgs;
use crate::display::DirectProgressUI;
use crate::input_file::{DownloadTarget, TargetSpec};
use purrdl_core::{
    AppConfig, CancelReason, EngineEvent, EngineHandle, EngineSnapshot, EngineTick,
    FileConflictPolicy, TaskId, TaskKind, TaskOptionPatch, TaskOptions, TaskSnapshot, TaskStatus,
    WorkerTuning, verify_file_checksum,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

const MAX_TORRENT_BYTES: usize = 16 * 1024 * 1024;

struct RetryItem {
    target: DownloadTarget,
    opts: TaskOptions,
    attempt: u64,
}

impl RetryItem {
    fn enqueue(&self, engine: &EngineHandle) -> Result<TaskId, String> {
        match &self.target {
            DownloadTarget::Uri(url) => engine.add_uri(vec![url.clone()], self.opts.clone()),
            DownloadTarget::TorrentFile(path) => {
                let bytes = std::fs::read(path).map_err(|err| format!("读取文件失败: {err}"))?;
                if bytes.len() > MAX_TORRENT_BYTES {
                    return Err("种子文件超过 16 MiB 限制".into());
                }
                engine.add_torrent(bytes, self.opts.clone())
            }
        }
        .map_err(|err| err.to_string())
    }
}

pub async fn run_direct(
    mut targets: Vec<TargetSpec>,
    args: &DownloadArgs,
    json_mode: bool,
    quiet: bool,
) -> ExitCode {
    if let Err(err) = args.prepare_targets(&mut targets) {
        eprintln!("错误: {err}");
        return ExitCode::FAILURE;
    }

    let mut tuning = WorkerTuning::default();
    if let Some(secs) = args.timeout {
        tuning.read_stall_timeout = Duration::from_secs(secs);
    }

    let rt_handle = tokio::runtime::Handle::current();
    let (engine, temp_db_to_clean) =
        match open_cli_engine(args.state_db.as_deref(), tuning, rt_handle) {
            Ok(pair) => pair,
            Err(err) => {
                eprintln!("错误: 无法初始化下载引擎: {err}");
                return ExitCode::FAILURE;
            }
        };

    let default_dir = match resolve_save_dir(args.dir.as_deref()) {
        Ok(d) => d,
        Err(err) => {
            eprintln!("错误: {err}");
            cleanup_engine(engine, temp_db_to_clean).await;
            return ExitCode::FAILURE;
        }
    };

    if let Err(err) = apply_engine_config(&engine, &default_dir, args) {
        eprintln!("错误: 应用配置失败: {err}");
        cleanup_engine(engine, temp_db_to_clean).await;
        return ExitCode::FAILURE;
    }

    let conflict_policy = args.conflict_policy();
    let mut ui = DirectProgressUI::new(json_mode, quiet);
    let events_rx = engine.subscribe();

    // Prune stale paused checkpoints whose temporary/partial files were removed from disk.
    let mut existing_tasks = Vec::new();
    for task in engine.list_tasks() {
        if task.status == TaskStatus::Paused && !has_resumable_disk_data(&task) {
            let _ = engine.remove(&task.id, false);
        } else {
            existing_tasks.push(task);
        }
    }

    let mut pending = HashMap::new();
    let mut failed_count = 0usize;

    for spec in targets {
        let task_dir = match spec.dir.as_deref() {
            Some(dir) => match resolve_save_dir(Some(dir)) {
                Ok(d) => d,
                Err(err) => {
                    ui.finish_error(
                        &TaskId::from("dir-error"),
                        &target_label(&spec.target),
                        &err,
                    );
                    failed_count += 1;
                    continue;
                }
            },
            None => default_dir.clone(),
        };

        let out_name = &spec.out;
        let mut opts = build_task_options(&spec, &task_dir, args);

        if let DownloadTarget::Uri(ref url) = spec.target
            && let Some(resumable) = existing_tasks.iter().find(|t| {
                t.status == TaskStatus::Paused
                    && t.dir == task_dir
                    && t.urls.first().is_some_and(|u| u == url)
                    && out_name.as_ref().is_none_or(|o| o == &t.filename)
            })
        {
            if args.no_resume || conflict_policy == FileConflictPolicy::Overwrite {
                let _ = engine.remove(&resumable.id, true);
            } else {
                // Apply newly supplied integrity/selection options before the worker starts.
                // Keep checkpoint defaults for retries when this invocation omitted them.
                let patch = TaskOptionPatch {
                    checksum: opts.checksum.clone().map(Some),
                    selected_files: opts.selected_files.clone().map(Some),
                    max_retries: Some(0),
                    ..Default::default()
                };
                opts.checksum = opts.checksum.or_else(|| resumable.options.checksum.clone());
                opts.selected_files = opts
                    .selected_files
                    .or_else(|| resumable.options.selected_files.clone());
                if opts.bt_trackers.is_empty() {
                    opts.bt_trackers.clone_from(&resumable.options.bt_trackers);
                }
                if let Err(err) = engine
                    .update_task_options(&resumable.id, patch)
                    .and_then(|()| engine.unpause(&resumable.id))
                {
                    ui.finish_error(&resumable.id, &resumable.filename, &err.to_string());
                    failed_count += 1;
                } else {
                    ui.log_resume(&resumable.filename);
                    ui.register_task(&resumable.id, &resumable.filename);
                    pending.insert(
                        resumable.id.clone(),
                        RetryItem {
                            target: spec.target,
                            opts,
                            attempt: 0,
                        },
                    );
                }
                continue;
            }
        }

        if args.no_resume
            && let Some(out) = out_name
        {
            let _ = std::fs::remove_file(task_dir.join(format!("{out}.purrdl")));
        }

        let item = RetryItem {
            target: spec.target,
            opts,
            attempt: 0,
        };
        enqueue_target(&engine, &mut ui, item, &mut pending, &mut failed_count);
    }

    if pending.is_empty() {
        cleanup_engine(engine, temp_db_to_clean).await;
        return if failed_count > 0 {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        };
    }

    let started_at = Instant::now();
    let mut completed_count = 0usize;
    let mut skipped_count = 0usize;
    let mut interrupted = false;
    let (retry_tx, mut retry_rx) = tokio::sync::mpsc::unbounded_channel::<RetryItem>();
    let mut scheduled_retries = 0usize;
    let mut checks = tokio::task::JoinSet::new();
    let (cancel_checks, check_cancelled) = tokio::sync::watch::channel(CancelReason::None);

    loop {
        if pending.is_empty() && scheduled_retries == 0 {
            break;
        }

        let event = tokio::select! {
            ev = events_rx.recv() => {
                let Ok(event) = ev else { break };
                // Only skipped files bypass the core's pre-finalization check. Verify those
                // with the same streaming implementation without blocking other tasks.
                if let EngineEvent::TaskSkipped { id, path, .. } = &event
                    && let Some(expected) = pending.get(id).and_then(|item| item.opts.checksum.clone())
                {
                    let id = id.clone();
                    let path = path.clone();
                    let cancelled = check_cancelled.clone();
                    checks.spawn(async move {
                        match verify_file_checksum(&path, &expected, &cancelled).await {
                            Ok(()) => event,
                            Err(err) => EngineEvent::TaskError {
                                id,
                                message: format!("{} 校验失败: {err}", expected.algo),
                            },
                        }
                    });
                    continue;
                }
                event
            }
            Some(checked) = checks.join_next() => match checked {
                Ok(event) => event,
                Err(err) => {
                    eprintln!("错误: 校验线程异常: {err}");
                    failed_count += 1;
                    break;
                }
            },
            Some(item) = retry_rx.recv() => {
                scheduled_retries = scheduled_retries.saturating_sub(1);
                enqueue_target(&engine, &mut ui, item, &mut pending, &mut failed_count);
                continue;
            }
            _ = tokio::signal::ctrl_c() => {
                interrupted = true;
                let _ = cancel_checks.send(CancelReason::Shutdown);
                let _ = engine.pause_all();
                let deadline = Instant::now() + Duration::from_millis(1500);
                while Instant::now() < deadline {
                    let any_active = pending.keys().any(|id| {
                        engine
                            .get_task(id)
                            .is_some_and(|t| t.status == TaskStatus::Active)
                    });
                    if !any_active {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                ui.finish_interrupted();
                break;
            }
        };

        match event {
            EngineEvent::Snapshot(EngineSnapshot { tasks, .. })
            | EngineEvent::Tick(EngineTick {
                updated_tasks: tasks,
                ..
            }) => {
                for task in &tasks {
                    if pending.contains_key(&task.id) {
                        ui.update_task(task);
                    }
                }
            }
            EngineEvent::TaskCompleted { id, path, filename } if pending.remove(&id).is_some() => {
                let task = engine.get_task(&id);
                if task.as_ref().is_some_and(|t| {
                    t.options.checksum.is_some() && t.checksum_verified != Some(true)
                }) {
                    ui.finish_error(&id, &filename, "仅支持单个文件的哈希校验");
                    let _ = engine.remove(&id, false);
                    failed_count += 1;
                    continue;
                }
                let total = task
                    .and_then(|t| t.total_length)
                    .or_else(|| std::fs::metadata(&path).ok().map(|m| m.len()))
                    .unwrap_or(0);
                ui.finish_completed(&id, &filename, &path, total);
                let _ = engine.remove(&id, false);
                completed_count += 1;
            }
            EngineEvent::TaskSkipped {
                id,
                path,
                filename,
                total_length,
            } if pending.remove(&id).is_some() => {
                ui.finish_skipped(&id, &filename, &path, total_length);
                let _ = engine.remove(&id, false);
                skipped_count += 1;
            }
            EngineEvent::TaskError { id, message } => {
                let Some(mut item) = pending.remove(&id) else {
                    continue;
                };
                let task = engine.get_task(&id);
                let name = task
                    .as_ref()
                    .map(|t| t.filename.as_str())
                    .unwrap_or(id.as_str());
                let message = if task
                    .as_ref()
                    .is_some_and(|t| t.checksum_verified == Some(false))
                    && let Some(spec) = &item.opts.checksum
                {
                    format!("{} 校验失败: {message}", spec.algo)
                } else {
                    message
                };
                let _ = engine.remove(&id, false);
                if item.attempt < args.retries {
                    item.attempt += 1;
                    ui.log_retry(
                        &id,
                        name,
                        item.attempt,
                        args.retries,
                        args.retry_wait,
                        &message,
                    );
                    scheduled_retries += 1;
                    let tx = retry_tx.clone();
                    let wait = Duration::from_secs(args.retry_wait);
                    tokio::spawn(async move {
                        if !wait.is_zero() {
                            tokio::time::sleep(wait).await;
                        }
                        let _ = tx.send(item);
                    });
                } else {
                    ui.finish_error(&id, name, &message);
                    failed_count += 1;
                }
            }
            _ => {}
        }
    }

    cleanup_engine(engine, temp_db_to_clean).await;

    if interrupted {
        return ExitCode::from(130);
    }
    ui.emit_json_summary(
        completed_count,
        skipped_count,
        failed_count,
        started_at.elapsed(),
    );
    if failed_count > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn apply_engine_config(
    engine: &EngineHandle,
    save_dir: &Path,
    args: &DownloadArgs,
) -> Result<(), String> {
    let mut cfg = engine.get_config();
    cfg.download_dir = save_dir.to_path_buf();
    cfg.max_concurrent_downloads = args.max_concurrent as usize;
    // The CLI owns retry timing and emits a retry event for each attempt.
    cfg.max_retries = 0;
    cfg.file_conflict_policy = args.conflict_policy();
    if let Some(splits) = args.splits {
        cfg.default_splits = splits as usize;
        cfg.lazy_ramp_up = false;
    } else {
        cfg.lazy_ramp_up = !args.no_heuristic;
        if let Some(max_splits) = args.max_splits {
            cfg.heuristic_max_splits = max_splits as usize;
        }
    }
    if let Some(limit) = args.limit {
        cfg.max_overall_download_limit = limit;
    }
    if let Some(up_limit) = args.upload_limit {
        cfg.bt_max_upload_limit = up_limit;
    }
    cfg.bt_seed_after_complete = args.seed;
    cfg.bt_enable_dht = !args.no_dht;
    if let Some(port) = args.bt_port {
        cfg.bt_listen_port = port;
    }
    if let Some(ref ua) = args.user_agent {
        cfg.user_agent = ua.clone();
    }
    if args.no_proxy {
        cfg.proxy = None;
    } else if let Some(ref proxy) = args.proxy {
        cfg.proxy = if proxy.trim().is_empty() {
            None
        } else {
            Some(proxy.trim().to_string())
        };
    }
    engine.update_config(cfg).map_err(|e| e.to_string())
}

fn build_task_options(spec: &TargetSpec, task_dir: &Path, args: &DownloadArgs) -> TaskOptions {
    let effective_splits = spec.splits.or(args.splits);
    let heuristic_override = if effective_splits.is_some() || args.no_heuristic {
        Some(false)
    } else {
        Some(true)
    };
    TaskOptions {
        dir: Some(task_dir.to_path_buf()),
        out: spec.out.clone(),
        splits: effective_splits.map(|s| s as usize),
        heuristic_override,
        headers: spec.headers.clone(),
        referer: spec.referer.clone().or_else(|| args.referer.clone()),
        user_agent: spec.user_agent.clone().or_else(|| args.user_agent.clone()),
        proxy: if args.no_proxy {
            None
        } else {
            args.proxy.clone()
        },
        no_proxy: args.no_proxy,
        max_download_limit: spec.max_download_limit.or(args.limit),
        conflict_policy: Some(args.conflict_policy()),
        checksum: spec.checksum.clone(),
        selected_files: spec.select_files.clone(),
        bt_trackers: spec.bt_trackers.clone(),
        ..Default::default()
    }
}

fn enqueue_target(
    engine: &EngineHandle,
    ui: &mut DirectProgressUI,
    item: RetryItem,
    pending: &mut HashMap<TaskId, RetryItem>,
    failed_count: &mut usize,
) {
    match item.enqueue(engine) {
        Ok(id) => {
            let name = engine
                .get_task(&id)
                .map(|t| t.filename)
                .unwrap_or_else(|| target_label(&item.target));
            ui.register_task(&id, &name);
            pending.insert(id, item);
        }
        Err(err) => {
            let error_id = match &item.target {
                DownloadTarget::Uri(_) => "add-error",
                DownloadTarget::TorrentFile(_) => "torrent-error",
            };
            ui.finish_error(&TaskId::from(error_id), &target_label(&item.target), &err);
            *failed_count += 1;
        }
    }
}

fn target_label(target: &DownloadTarget) -> String {
    match target {
        DownloadTarget::Uri(u) => u.clone(),
        DownloadTarget::TorrentFile(p) => p.display().to_string(),
    }
}

fn open_cli_engine(
    custom_db: Option<&Path>,
    tuning: WorkerTuning,
    rt_handle: tokio::runtime::Handle,
) -> Result<(EngineHandle, Option<PathBuf>), String> {
    let primary = custom_db
        .map(PathBuf::from)
        .unwrap_or_else(AppConfig::cli_db_path);
    match EngineHandle::start_with_tuning(&primary, rt_handle.clone(), tuning) {
        Ok(engine) => Ok((engine, None)),
        Err(first_err) => {
            let suffix = format!(
                "purrdl-cli-{}-{}.redb",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            );
            let fallback = std::env::temp_dir().join(suffix);
            let engine = EngineHandle::start_with_tuning(&fallback, rt_handle, tuning).map_err(
                |fallback_err| {
                    format!("{first_err} (temp db fallback also failed: {fallback_err})")
                },
            )?;
            Ok((engine, Some(fallback)))
        }
    }
}

fn resolve_save_dir(dir: Option<&Path>) -> Result<PathBuf, String> {
    let target = match dir {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => std::env::current_dir().map_err(|e| format!("无法获取当前工作目录: {e}"))?,
    };
    std::fs::create_dir_all(&target)
        .map_err(|e| format!("无法创建保存目录 {}: {e}", target.display()))?;
    Ok(target)
}

fn has_resumable_disk_data(task: &TaskSnapshot) -> bool {
    match task.kind {
        TaskKind::Http => {
            !task.segments.is_empty()
                && task.dir.join(format!("{}.purrdl", task.filename)).is_file()
        }
        TaskKind::BitTorrent => task.target_path.exists(),
    }
}

async fn cleanup_engine(engine: EngineHandle, temp_db: Option<PathBuf>) {
    engine.shutdown_and_wait().await;
    if let Some(path) = temp_db {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_target_limit_can_override_or_disable_the_default() {
        let args = DownloadArgs {
            limit: Some(4096),
            ..Default::default()
        };
        let mut spec = TargetSpec::from_target(DownloadTarget::Uri("https://example.com".into()));
        for (limit, expected) in [(None, 4096), (Some(123), 123), (Some(0), 0)] {
            spec.max_download_limit = limit;
            assert_eq!(
                build_task_options(&spec, Path::new("."), &args).max_download_limit,
                Some(expected)
            );
        }
    }

    #[test]
    fn native_options_keep_one_based_selection_for_magnets_and_local_torrents() {
        let args = DownloadArgs {
            checksum: Some("a".repeat(64)),
            select_file: Some("1,3-4".into()),
            bt_trackers: vec!["udp://one,udp://two".into()],
            ..Default::default()
        };
        for target in [
            DownloadTarget::Uri(
                "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&tr=udp://original"
                    .into(),
            ),
            DownloadTarget::TorrentFile("sample.torrent".into()),
        ] {
            let mut spec = TargetSpec::from_target(target.clone());
            spec.bt_trackers.push("https://three/announce".into());
            args.prepare_targets(std::slice::from_mut(&mut spec))
                .unwrap();
            let opts = build_task_options(&spec, Path::new("."), &args);
            assert_eq!(spec.target, target);
            assert_eq!(opts.selected_files, Some(vec![1, 3, 4]));
            assert_eq!(
                opts.bt_trackers,
                ["udp://one", "udp://two", "https://three/announce"]
            );
            assert_eq!(
                opts.checksum.unwrap().to_aria2_string(),
                format!("sha-256={}", "a".repeat(64))
            );
        }
    }
}
