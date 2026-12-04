use crate::cli::{DownloadArgs, DownloadTarget, parse_headers};
use crate::display::DirectProgressUI;
use purrdl_core::{
    AppConfig, EngineEvent, EngineHandle, FileConflictPolicy, TaskId, TaskKind, TaskOptions,
    TaskSnapshot, TaskStatus,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

const MAX_TORRENT_BYTES: usize = 16 * 1024 * 1024;

pub async fn run_direct(
    targets: Vec<DownloadTarget>,
    args: &DownloadArgs,
    json_mode: bool,
    quiet: bool,
) -> ExitCode {
    let headers = match parse_headers(&args.headers) {
        Ok(h) => h,
        Err(err) => {
            eprintln!("错误: {err}");
            return ExitCode::FAILURE;
        }
    };

    let rt_handle = tokio::runtime::Handle::current();
    let (engine, temp_db_to_clean) = match open_cli_engine(args.state_db.as_deref(), rt_handle) {
        Ok(pair) => pair,
        Err(err) => {
            eprintln!("错误: 无法初始化下载引擎: {err}");
            return ExitCode::FAILURE;
        }
    };

    let save_dir = match resolve_save_dir(args.dir.as_deref()) {
        Ok(d) => d,
        Err(err) => {
            eprintln!("错误: {err}");
            cleanup_engine(engine, temp_db_to_clean);
            return ExitCode::FAILURE;
        }
    };

    // Apply CLI overrides onto engine config.
    let conflict_policy = args.conflict_policy();
    let mut cfg = engine.get_config();
    cfg.download_dir = save_dir.clone();
    cfg.max_concurrent_downloads = args.max_concurrent as usize;
    cfg.file_conflict_policy = conflict_policy;
    if let Some(splits) = args.splits {
        cfg.default_splits = splits as usize;
        cfg.lazy_ramp_up = false;
    } else {
        cfg.lazy_ramp_up = !args.no_heuristic;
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
    if let Some(ref proxy) = args.proxy {
        cfg.proxy = if proxy.trim().is_empty() {
            None
        } else {
            Some(proxy.trim().to_string())
        };
    }
    if let Err(err) = engine.update_config(cfg) {
        eprintln!("错误: 应用配置失败: {err}");
        cleanup_engine(engine, temp_db_to_clean);
        return ExitCode::FAILURE;
    }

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
    let multi_target = targets.len() > 1;
    let mut tracked_ids: HashSet<TaskId> = HashSet::new();
    let mut task_names: HashMap<TaskId, String> = HashMap::new();
    let mut failed_count = 0usize;

    let heuristic_override = if args.splits.is_some() || args.no_heuristic {
        Some(false)
    } else {
        Some(true)
    };

    for target in targets {
        let out_name = if !multi_target {
            args.out.clone()
        } else {
            None
        };
        let opts = TaskOptions {
            dir: Some(save_dir.clone()),
            out: out_name.clone(),
            splits: args.splits.map(|s| s as usize),
            heuristic_override,
            headers: headers.clone(),
            referer: args.referer.clone(),
            user_agent: args.user_agent.clone(),
            proxy: args.proxy.clone(),
            max_download_limit: args.limit,
            conflict_policy: Some(conflict_policy),
            pause_on_add: false,
        };

        match target {
            DownloadTarget::Uri(url) => {
                // Auto-resume matching interrupted CLI download when disk checkpoint still exists.
                if let Some(resumable) = existing_tasks.iter().find(|t| {
                    t.status == TaskStatus::Paused
                        && t.dir == save_dir
                        && t.urls.first().is_some_and(|u| u == &url)
                        && out_name.as_ref().is_none_or(|o| o == &t.filename)
                }) {
                    if conflict_policy == FileConflictPolicy::Overwrite {
                        let _ = engine.remove(&resumable.id, true);
                    } else {
                        if let Err(err) = engine.unpause(&resumable.id) {
                            ui.finish_error(&resumable.id, &resumable.filename, &err.to_string());
                            failed_count += 1;
                        } else {
                            ui.log_resume(&resumable.filename);
                            ui.register_task(&resumable.id, &resumable.filename);
                            tracked_ids.insert(resumable.id.clone());
                            task_names.insert(resumable.id.clone(), resumable.filename.clone());
                        }
                        continue;
                    }
                }

                match engine.add_uri(vec![url.clone()], opts) {
                    Ok(id) => {
                        let name = engine
                            .get_task(&id)
                            .map(|t| t.filename)
                            .unwrap_or_else(|| url.clone());
                        ui.register_task(&id, &name);
                        tracked_ids.insert(id.clone());
                        task_names.insert(id, name);
                    }
                    Err(err) => {
                        ui.finish_error(&TaskId::from("add-error"), &url, &err.to_string());
                        failed_count += 1;
                    }
                }
            }
            DownloadTarget::TorrentFile(path) => match std::fs::read(&path) {
                Ok(bytes) if bytes.len() > MAX_TORRENT_BYTES => {
                    ui.finish_error(
                        &TaskId::from("torrent-error"),
                        &path.display().to_string(),
                        "种子文件超过 16 MiB 限制",
                    );
                    failed_count += 1;
                }
                Ok(bytes) => match engine.add_torrent(bytes, opts) {
                    Ok(id) => {
                        let name = engine
                            .get_task(&id)
                            .map(|t| t.filename)
                            .unwrap_or_else(|| path.display().to_string());
                        ui.register_task(&id, &name);
                        tracked_ids.insert(id.clone());
                        task_names.insert(id, name);
                    }
                    Err(err) => {
                        ui.finish_error(
                            &TaskId::from("torrent-error"),
                            &path.display().to_string(),
                            &err.to_string(),
                        );
                        failed_count += 1;
                    }
                },
                Err(err) => {
                    ui.finish_error(
                        &TaskId::from("torrent-error"),
                        &path.display().to_string(),
                        &format!("读取文件失败: {err}"),
                    );
                    failed_count += 1;
                }
            },
        }
    }

    if tracked_ids.is_empty() {
        cleanup_engine(engine, temp_db_to_clean);
        return if failed_count > 0 {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        };
    }

    let started_at = Instant::now();
    let mut completed_count = 0usize;
    let mut skipped_count = 0usize;
    let mut pending = tracked_ids.clone();
    let mut interrupted = false;

    loop {
        if pending.is_empty() {
            break;
        }

        tokio::select! {
            ev = events_rx.recv() => {
                match ev {
                    Ok(EngineEvent::Snapshot(snap)) => {
                        for task in &snap.tasks {
                            if pending.contains(&task.id) {
                                task_names.insert(task.id.clone(), task.filename.clone());
                                ui.update_task(task);
                            }
                        }
                    }
                    Ok(EngineEvent::TaskCompleted { id, path, filename }) => {
                        if pending.remove(&id) {
                            let total = engine
                                .get_task(&id)
                                .and_then(|t| t.total_length)
                                .or_else(|| std::fs::metadata(&path).ok().map(|m| m.len()))
                                .unwrap_or(0);
                            ui.finish_completed(&id, &filename, &path, total);
                            let _ = engine.remove(&id, false);
                            completed_count += 1;
                        }
                    }
                    Ok(EngineEvent::TaskSkipped { id, path, filename, total_length }) => {
                        if pending.remove(&id) {
                            ui.finish_skipped(&id, &filename, &path, total_length);
                            let _ = engine.remove(&id, false);
                            skipped_count += 1;
                        }
                    }
                    Ok(EngineEvent::TaskError { id, message }) => {
                        if pending.remove(&id) {
                            let name = task_names
                                .get(&id)
                                .cloned()
                                .unwrap_or_else(|| id.to_string());
                            ui.finish_error(&id, &name, &message);
                            let _ = engine.remove(&id, false);
                            failed_count += 1;
                        }
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            _ = tokio::signal::ctrl_c() => {
                interrupted = true;
                let _ = engine.pause_all();
                // Wait briefly for active workers to flush durable checkpoints to redb.
                let deadline = Instant::now() + Duration::from_millis(1500);
                while Instant::now() < deadline {
                    let any_active = pending.iter().any(|id| {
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
        }
    }

    cleanup_engine(engine, temp_db_to_clean);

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

fn open_cli_engine(
    custom_db: Option<&Path>,
    rt_handle: tokio::runtime::Handle,
) -> Result<(EngineHandle, Option<PathBuf>), String> {
    let primary = custom_db
        .map(PathBuf::from)
        .unwrap_or_else(AppConfig::cli_db_path);
    match EngineHandle::start(&primary, rt_handle.clone()) {
        Ok(engine) => Ok((engine, None)),
        Err(first_err) => {
            // Concurrent CLI process holds the exclusive redb lock; fall back cleanly to an
            // ephemeral session database so multiple terminals can download simultaneously.
            let suffix = format!(
                "purrdl-cli-{}-{}.redb",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            );
            let fallback = std::env::temp_dir().join(suffix);
            let engine = EngineHandle::start(&fallback, rt_handle).map_err(|fallback_err| {
                format!("{first_err} (temp db fallback also failed: {fallback_err})")
            })?;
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

fn cleanup_engine(engine: EngineHandle, temp_db: Option<PathBuf>) {
    engine.shutdown();
    drop(engine);
    if let Some(path) = temp_db {
        let _ = std::fs::remove_file(path);
    }
}
