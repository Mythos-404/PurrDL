mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use axum::routing::get;
use common::{TestServerState, make_deterministic_payload, sha256_bytes, spawn_test_server};
use purrdl_core::{
    AppConfig, ChecksumSpec, CoreError, EngineEvent, EngineHandle, FileConflictPolicy,
    PostCompleteAction, QueuePositionHow, TaskId, TaskOptionPatch, TaskOptions, TaskSnapshot,
    TaskStatus,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::time::timeout;

fn start(tmp: &TempDir) -> EngineHandle {
    let engine = EngineHandle::start(
        tmp.path().join("tasks.redb"),
        tokio::runtime::Handle::current(),
    )
    .unwrap();
    engine
        .update_config(AppConfig {
            download_dir: tmp.path().to_owned(),
            ..Default::default()
        })
        .unwrap();
    engine
}

async fn serve(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

async fn wait(engine: &EngineHandle, id: &TaskId, status: TaskStatus) -> TaskSnapshot {
    let events = engine.subscribe();
    timeout(Duration::from_secs(10), async {
        loop {
            let task = engine.get_task(id).unwrap();
            if task.status == status {
                return task;
            }
            assert_ne!(task.status, TaskStatus::Error, "{:?}", task.error_message);
            events.recv().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timeout waiting for {status:?}: {:?}", engine.get_task(id)))
}

#[tokio::test]
async fn disk_precheck_fails_before_http_preallocation_without_retrying() {
    let tmp = TempDir::new().unwrap();
    let engine = start(&tmp);
    let base = serve(Router::new().route(
        "/huge",
        get(|| async {
            Response::builder()
                .status(StatusCode::PARTIAL_CONTENT)
                .header(header::CONTENT_RANGE, format!("bytes 0-0/{}", u64::MAX / 2))
                .body(Body::from("x"))
                .unwrap()
        }),
    ))
    .await;
    let id = engine
        .add_uri(vec![format!("{base}/huge")], TaskOptions::default())
        .unwrap();
    let failed = wait(&engine, &id, TaskStatus::Error).await;
    assert!(
        failed
            .error_message
            .unwrap()
            .contains("insufficient disk space")
    );
    assert_eq!(failed.retry_count, 0);
    assert!(!tmp.path().join("huge.purrdl").exists());
    engine.shutdown_and_wait().await;
}

#[tokio::test]
async fn v2_only_magnet_can_be_queued_but_cannot_be_edited_as_http() {
    let tmp = TempDir::new().unwrap();
    let engine = start(&tmp);
    let hash = "ab".repeat(32);
    let id = engine
        .add_uri(
            vec![format!("magnet:?xt=urn:btmh:1220{hash}")],
            TaskOptions {
                pause_on_add: true,
                ..Default::default()
            },
        )
        .unwrap();
    let task = engine.get_task(&id).unwrap();
    assert_eq!(task.bt.unwrap().info_hash, hash);
    assert!(task.mirrors.is_empty());
    let url = "https://example.com/file".to_owned();
    assert!(matches!(
        engine.refresh_task_url(&id, vec![url.clone()]),
        Err(CoreError::InvalidState(_))
    ));
    assert!(matches!(
        engine.change_uris(&id, 1, &[], &[url], None),
        Err(CoreError::InvalidState(_))
    ));
    engine.shutdown_and_wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn sha256_verified_before_publish_and_mismatch_removes_only_temp() {
    let tmp = TempDir::new().unwrap();
    let engine = start(&tmp);
    for (name, size, supports_range) in [
        ("segmented", 2 * 1024 * 1024 + 7, true),
        ("stream", 16384, false),
        ("empty", 0, false),
    ] {
        let data = Arc::new(make_deterministic_payload(size));
        let url = spawn_test_server(TestServerState {
            data: data.clone(),
            supports_range,
            throttle_first_range_ms: 0,
        })
        .await;
        let spec = ChecksumSpec::parse(&format!("sha-256={}", sha256_bytes(&data))).unwrap();
        let mut opts = TaskOptions {
            checksum: Some(spec),
            out: Some(name.into()),
            splits: Some(4),
            heuristic_override: Some(false),
            conflict_policy: Some(FileConflictPolicy::Overwrite),
            ..Default::default()
        };
        let good = engine.add_uri(vec![url.clone()], opts.clone()).unwrap();
        let done = wait(&engine, &good, TaskStatus::Complete).await;
        assert_eq!(done.checksum_verified, Some(true));
        assert!(!done.verifying);
        assert_eq!(std::fs::read(&done.target_path).unwrap(), *data);
        // A corrupt replacement must not destroy the existing destination, even for Overwrite.
        std::fs::write(&done.target_path, b"previous").unwrap();
        opts.checksum = Some(ChecksumSpec::parse(&"0".repeat(64)).unwrap());
        let bad = engine.add_uri(vec![url], opts).unwrap();
        let failed = wait(&engine, &bad, TaskStatus::Error).await;
        assert_eq!(failed.checksum_verified, Some(false));
        assert_eq!(failed.retry_count, 0);
        assert!(
            failed
                .error_message
                .unwrap()
                .contains("sha-256 checksum mismatch")
        );
        assert_eq!(std::fs::read(&done.target_path).unwrap(), b"previous");
        assert!(!tmp.path().join(format!("{name}.purrdl")).exists());
        assert!(failed.segments.is_empty());
    }
    engine.shutdown_and_wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn refresh_presigned_url_keeps_durable_prefix_across_etag_change() {
    let tmp = TempDir::new().unwrap();
    let engine = start(&tmp);
    let data = Arc::new(make_deterministic_payload(3 * 1024 * 1024));
    let old = spawn_test_server(TestServerState {
        data: data.clone(),
        supports_range: true,
        throttle_first_range_ms: 35,
    })
    .await;
    let opts = TaskOptions {
        splits: Some(1),
        checksum: Some(ChecksumSpec::parse(&sha256_bytes(&data)).unwrap()),
        ..Default::default()
    };
    let events = engine.subscribe();
    let id = engine.add_uri(vec![old.clone()], opts).unwrap();
    timeout(Duration::from_secs(5), async {
        loop {
            if let EngineEvent::Tick(tick) = events.recv().await.unwrap()
                && tick
                    .updated_tasks
                    .iter()
                    .any(|t| t.id == id && t.completed_length > 0)
            {
                break;
            }
        }
    })
    .await
    .unwrap();
    assert!(matches!(
        engine.refresh_task_url(&id, vec![old.clone()]),
        Err(CoreError::InvalidState(_))
    ));
    engine.pause(&id).unwrap();
    let paused = wait(&engine, &id, TaskStatus::Paused).await;
    let prefix = paused.completed_length as usize;
    assert!(prefix > 0 && prefix < data.len());
    let part = tmp.path().join("verified_payload.bin.purrdl");
    assert_eq!(&std::fs::read(&part).unwrap()[..prefix], &data[..prefix]);
    // The replacement server has a new ETag and refuses to serve the old prefix, except for the probe.
    let requested = Arc::new(AtomicUsize::new(0));
    let observed = requested.clone();
    let content = data.clone();
    let new = serve(Router::new().route(
        "/new",
        get(move |headers: HeaderMap| {
            let data = content.clone();
            let requested = observed.clone();
            async move {
                let range = headers[header::RANGE]
                    .to_str()
                    .unwrap()
                    .strip_prefix("bytes=")
                    .unwrap();
                let (s, e) = range.split_once('-').unwrap();
                let start = s.parse::<usize>().unwrap();
                let end = e.parse::<usize>().unwrap();
                if end != 0 {
                    if start < prefix || headers.get(header::IF_RANGE).unwrap() != "\"new\"" {
                        return Response::builder()
                            .status(StatusCode::FORBIDDEN)
                            .body(Body::empty())
                            .unwrap();
                    }
                    requested.fetch_add(end - start + 1, Ordering::Relaxed);
                }
                Response::builder()
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header(header::ETAG, "\"new\"")
                    .header(
                        header::CONTENT_RANGE,
                        format!("bytes {start}-{end}/{}", data.len()),
                    )
                    .body(Body::from(data[start..=end].to_vec()))
                    .unwrap()
            }
        }),
    ))
    .await;
    for invalid in [vec![], vec!["file:///file".into()], vec!["".into()]] {
        assert!(matches!(
            engine.refresh_task_url(&id, invalid),
            Err(CoreError::InvalidUrl(_))
        ));
    }
    let new = format!("{new}/new?token=b");
    engine.refresh_task_url(&id, vec![new.clone()]).unwrap();
    assert_eq!(engine.get_task(&id).unwrap().urls, [new]);
    engine.unpause(&id).unwrap();
    let complete = wait(&engine, &id, TaskStatus::Complete).await;
    assert_eq!(complete.checksum_verified, Some(true));
    assert_eq!(requested.load(Ordering::Relaxed), data.len() - prefix);
    assert_eq!(std::fs::read(complete.target_path).unwrap(), *data);
    assert!(matches!(
        engine.refresh_task_url(&id, vec![old]),
        Err(CoreError::InvalidState(_))
    ));
    engine.shutdown_and_wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn live_mirrors_limit_and_active_only_ticks() {
    let tmp = TempDir::new().unwrap();
    let engine = start(&tmp);
    let data = Arc::new(make_deterministic_payload(2 * 1024 * 1024));
    let url = spawn_test_server(TestServerState {
        data: data.clone(),
        supports_range: true,
        throttle_first_range_ms: 0,
    })
    .await;
    let other = format!("{url}?mirror=1");
    let paused = engine
        .add_uri(
            vec![url.clone()],
            TaskOptions {
                pause_on_add: true,
                ..Default::default()
            },
        )
        .unwrap();
    let mut cfg = engine.get_config();
    cfg.schedule_limit_enabled = true;
    cfg.schedule_start_minute = cfg.schedule_end_minute;
    cfg.schedule_download_limit = 8 * 1024 * 1024;
    engine.update_config(cfg).unwrap();
    let events = engine.subscribe();
    let id = engine
        .add_uri(
            vec![url.clone()],
            TaskOptions {
                splits: Some(1),
                max_download_limit: Some(128 * 1024),
                ..Default::default()
            },
        )
        .unwrap();
    let mut snap = engine.snapshot();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await.unwrap() {
                EngineEvent::Snapshot(full) => snap = full,
                EngineEvent::Tick(tick) => {
                    assert_eq!(tick.updated_tasks.len(), 1);
                    let task = &tick.updated_tasks[0];
                    assert_eq!(task.id, id);
                    assert_eq!(tick.stats.num_active, 1);
                    assert_eq!(tick.effective_download_limit, 8 * 1024 * 1024);
                    if task.mirrors[0].total_bytes > 0 {
                        assert_eq!(task.mirrors[0].active_workers, 1);
                        assert!(task.mirrors[0].ewma_bps > 0);
                        snap.apply_tick(tick);
                        break;
                    }
                }
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(snap.tasks.len(), 2);
    assert!(
        snap.tasks
            .iter()
            .any(|t| t.id == paused && t.status == TaskStatus::Paused)
    );
    assert!(
        snap.tasks
            .iter()
            .any(|t| t.id == id && t.completed_length > 0)
    );
    assert!(matches!(
        engine.change_uris(&id, 1, &[], &["ftp://bad".into()], None),
        Err(CoreError::InvalidUrl(_))
    ));
    assert_eq!(
        engine
            .change_uris(&id, 1, &[], std::slice::from_ref(&other), Some(0))
            .unwrap(),
        (0, 1)
    );
    let task = engine.get_task(&id).unwrap();
    assert_eq!(task.urls, [other.clone(), url.clone()]);
    assert_eq!(task.mirrors[0].url, other);
    assert_eq!(task.mirrors[1].active_workers, 1);
    assert_eq!(
        engine
            .change_uris(&id, 1, &[other, url], &[], None)
            .unwrap(),
        (1, 0)
    );
    engine
        .update_task_options(
            &id,
            TaskOptionPatch {
                max_download_limit: Some(0),
                ..Default::default()
            },
        )
        .unwrap();
    let done = timeout(
        Duration::from_secs(8),
        wait(&engine, &id, TaskStatus::Complete),
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(&done.target_path).unwrap(), *data);
    assert_eq!(done.mirrors[0].ewma_bps, 0);
    assert_eq!(done.mirrors[0].active_workers, 0);
    engine.shutdown_and_wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queue_controls_persist_and_scheduler_obeys_order_and_patched_options() {
    let tmp = TempDir::new().unwrap();
    let base = serve(Router::new().route(
        "/ok",
        get(|headers: HeaderMap| async move {
            if headers.get("x-test").is_none() {
                return (StatusCode::FORBIDDEN, "bad header");
            }
            (StatusCode::OK, "ok")
        }),
    ))
    .await;
    let engine = start(&tmp);
    let mut cfg = engine.get_config();
    cfg.max_concurrent_downloads = 1;
    engine.update_config(cfg).unwrap();
    let mut ids = Vec::new();
    for name in ["one", "two", "three"] {
        let id = engine
            .add_uri(
                vec![format!("{base}/old")],
                TaskOptions {
                    pause_on_add: true,
                    out: Some(name.into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            engine
                .change_uris(
                    &id,
                    1,
                    &[format!("{base}/old")],
                    &[format!("{base}/ok")],
                    None
                )
                .unwrap(),
            (1, 1)
        );
        engine
            .update_task_options(
                &id,
                TaskOptionPatch {
                    headers: Some([("x-test".into(), "present".into())].into()),
                    referer: Some(Some("https://example.com/".into())),
                    proxy: Some(None),
                    user_agent: Some(None),
                    no_proxy: Some(true),
                    splits: Some(2),
                    heuristic_override: Some(false),
                    checksum: Some(Some(ChecksumSpec::parse(&sha256_bytes(b"ok")).unwrap())),
                    max_retries: Some(0),
                    retry_wait_secs: Some(0),
                    ..Default::default()
                },
            )
            .unwrap();
        ids.push(id);
    }
    assert_eq!(
        engine
            .change_position(&ids[2], 0, QueuePositionHow::Set)
            .unwrap(),
        0
    );
    assert_eq!(
        engine
            .change_position(&ids[1], -1, QueuePositionHow::Cur)
            .unwrap(),
        1
    );
    assert_eq!(
        engine
            .change_position(&ids[2], 0, QueuePositionHow::End)
            .unwrap(),
        2
    );
    let expected = vec![ids[1].clone(), ids[0].clone(), ids[2].clone()];
    let order = |e: &EngineHandle| {
        e.tell_waiting()
            .into_iter()
            .map(|t| t.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(order(&engine), expected);
    engine.shutdown_and_wait().await;
    let engine = EngineHandle::start(
        tmp.path().join("tasks.redb"),
        tokio::runtime::Handle::current(),
    )
    .unwrap();
    assert_eq!(order(&engine), expected);
    let events = engine.subscribe();
    engine.unpause_all().unwrap();
    let mut started = Vec::new();
    timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await.unwrap() {
                EngineEvent::TaskStarted(id) => started.push(id),
                EngineEvent::TaskCompleted { id, .. } if id == expected[2] => break,
                EngineEvent::TaskError { message, .. } => panic!("{message}"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(started, expected);
    assert!(
        engine
            .tell_stopped()
            .iter()
            .all(|t| t.checksum_verified == Some(true))
    );
    engine.shutdown_and_wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn daemon_retries_503_and_fires_one_shot_only_when_queue_drains() {
    let tmp = TempDir::new().unwrap();
    let engine = start(&tmp);
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let third_503_at = Arc::new(Mutex::new(None::<Instant>));
    let retry_elapsed = Arc::new(Mutex::new(None::<Duration>));
    let third_503_slot = third_503_at.clone();
    let retry_elapsed_slot = retry_elapsed.clone();
    let base = serve(
        Router::new()
            .route(
                "/download",
                get(move || {
                    let n = counter.fetch_add(1, Ordering::Relaxed);
                    let third_503_slot = third_503_slot.clone();
                    let retry_elapsed_slot = retry_elapsed_slot.clone();
                    async move {
                        // Exhaust the HTTP probe's own three attempts before the engine-level retry.
                        if n < 3 {
                            if n == 2 {
                                *third_503_slot.lock().unwrap() = Some(Instant::now());
                            }
                            return Response::builder().status(503).body(Body::empty()).unwrap();
                        }
                        if n == 3
                            && let Some(when) = *third_503_slot.lock().unwrap()
                        {
                            *retry_elapsed_slot.lock().unwrap() = Some(when.elapsed());
                        }
                        Response::builder()
                            .header(
                                header::CONTENT_DISPOSITION,
                                "attachment; filename=\"archive.zip\"",
                            )
                            .body(Body::from("data"))
                            .unwrap()
                    }
                }),
            )
            .route("/ok", get(|| async { "ok" })),
    )
    .await;
    let mut config = engine.get_config();
    config.auto_categorize = true;
    config.max_concurrent_downloads = 1;
    config.retry_wait_secs = 1;
    engine.update_config(config).unwrap();
    engine.set_post_complete_action(PostCompleteAction::Sleep);
    let events = engine.subscribe();
    let id = engine
        .add_uri(
            vec![format!("{base}/download?id=123")],
            TaskOptions::default(),
        )
        .unwrap();
    let mut starts = 0;
    let mut retry_queued = false;
    let mut actions = 0;
    timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await.unwrap() {
                EngineEvent::TaskStarted(key) if key == id => {
                    starts += 1;
                }
                EngineEvent::Snapshot(snap)
                    if !retry_queued
                        && snap.tasks.iter().any(|t| {
                            t.id == id && t.status == TaskStatus::Waiting && t.retry_count == 1
                        }) =>
                {
                    retry_queued = true;
                    // An unrelated scheduler notification must not bypass the retry deadline.
                    engine
                        .add_uri(vec![format!("{base}/ok")], TaskOptions::default())
                        .unwrap();
                }
                EngineEvent::TaskError { message, .. } => {
                    panic!("unexpected terminal error: {message}")
                }
                EngineEvent::AllTasksFinished { action } => {
                    assert_eq!(action, PostCompleteAction::Sleep);
                    assert_eq!(engine.tell_stopped().len(), 2);
                    actions += 1;
                    break;
                }
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    assert!(retry_queued);
    let backoff = retry_elapsed
        .lock()
        .unwrap()
        .expect("retry request should arrive after 503 backoff");
    assert!(
        backoff >= Duration::from_millis(900),
        "expected >= 900ms backoff between 3rd 503 and retry, got {backoff:?}"
    );
    assert_eq!(starts, 2);
    let done = engine.get_task(&id).unwrap();
    assert_eq!(done.retry_count, 1);
    assert_eq!(done.target_path, tmp.path().join("Archives/archive.zip"));
    assert_eq!(std::fs::read(done.target_path).unwrap(), b"data");
    assert_eq!(engine.get_post_complete_action(), PostCompleteAction::None);
    let third = engine
        .add_uri(vec![format!("{base}/ok")], TaskOptions::default())
        .unwrap();
    wait(&engine, &third, TaskStatus::Complete).await;
    while let Ok(ev) = events.try_recv() {
        if matches!(ev, EngineEvent::AllTasksFinished { .. }) {
            actions += 1;
        }
    }
    assert_eq!(actions, 1);
    engine.shutdown_and_wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_during_backoff_and_nonretryable_errors_stay_stopped() {
    let tmp = TempDir::new().unwrap();
    let engine = start(&tmp);
    let base =
        serve(Router::new().route("/retry", get(|| async { StatusCode::REQUEST_TIMEOUT }))).await;
    let events = engine.subscribe();
    let id = engine
        .add_uri(
            vec![format!("{base}/retry")],
            TaskOptions {
                retry_wait_secs: Some(1),
                ..Default::default()
            },
        )
        .unwrap();
    timeout(Duration::from_secs(3), async {
        loop {
            if let EngineEvent::Snapshot(snap) = events.recv().await.unwrap()
                && snap
                    .tasks
                    .iter()
                    .any(|t| t.id == id && t.retry_count == 1 && t.status == TaskStatus::Waiting)
            {
                break;
            }
        }
    })
    .await
    .unwrap();
    engine.pause(&id).unwrap();
    let missing = engine
        .add_uri(vec![format!("{base}/missing")], TaskOptions::default())
        .unwrap();
    assert_eq!(
        wait(&engine, &missing, TaskStatus::Error).await.retry_count,
        0
    );
    engine
        .refresh_task_url(&missing, vec![format!("{base}/fixed")])
        .unwrap();
    assert!(engine.get_task(&missing).unwrap().error_message.is_none());
    let idle = engine.subscribe();
    tokio::time::sleep(Duration::from_millis(1150)).await;
    assert_eq!(engine.get_task(&id).unwrap().status, TaskStatus::Paused);
    let mut unexpected = Vec::new();
    while let Ok(ev) = idle.try_recv() {
        unexpected.push(ev);
    }
    assert!(
        unexpected.is_empty(),
        "unexpected idle events: {unexpected:?}"
    );
    engine.shutdown_and_wait().await;
}
