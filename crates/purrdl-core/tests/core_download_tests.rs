mod common;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::routing::get;
use common::{
    TestServerState, async_stream_chunks, make_deterministic_payload, sha256_bytes,
    spawn_test_server,
};
use purrdl_core::{EngineEvent, EngineHandle, TaskOptions, TaskStatus};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::net::TcpListener;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn segmented_download_with_work_stealing_matches_sha256() {
    let payload = Arc::new(make_deterministic_payload(4 * 1024 * 1024 + 137)); // ~4 MiB
    let expected_hash = sha256_bytes(&payload);

    let url = spawn_test_server(TestServerState {
        data: Arc::clone(&payload),
        supports_range: true,
        throttle_first_range_ms: 40, // Slow down worker 0 to trigger work-stealing
    })
    .await;

    let tmp = TempDir::new().unwrap();
    let engine = EngineHandle::start(
        tmp.path().join("test.redb"),
        tokio::runtime::Handle::current(),
    )
    .unwrap();
    let events = engine.subscribe();

    let id = engine
        .add_uri(
            vec![url],
            TaskOptions {
                dir: Some(tmp.path().to_path_buf()),
                splits: Some(4),
                ..Default::default()
            },
        )
        .unwrap();

    let mut max_observed_segments = 0usize;
    let completed_path = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match events.recv().await.unwrap() {
                EngineEvent::Tick(tick) => {
                    if let Some(t) = tick.updated_tasks.iter().find(|t| t.id == id) {
                        max_observed_segments = max_observed_segments.max(t.segments.len());
                    }
                }
                EngineEvent::TaskCompleted { id: cid, path, .. } if cid == id => return path,
                EngineEvent::TaskError { id: eid, message } if eid == id => {
                    panic!("download failed: {message}");
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for segmented download");

    let snap = engine.get_task(&id).unwrap();
    assert_eq!(snap.status, TaskStatus::Complete);
    assert_eq!(snap.filename, "verified_payload.bin");
    assert_eq!(snap.total_length, Some(payload.len() as u64));
    // Work-stealing should have bisected the throttled segment during download,
    // and completed tasks release segment metadata to keep idle RAM minimal.
    assert!(
        max_observed_segments >= 4,
        "expected >= 4 segments during download, got {max_observed_segments}"
    );
    assert!(
        snap.segments.is_empty(),
        "completed task should clear segments to free RAM"
    );

    let written = std::fs::read(&completed_path).unwrap();
    assert_eq!(written.len(), payload.len());
    assert_eq!(sha256_bytes(&written), expected_hash);

    engine.shutdown_and_wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fallback_single_stream_when_range_unsupported() {
    let payload = Arc::new(make_deterministic_payload(600 * 1024));
    let expected_hash = sha256_bytes(&payload);

    let url = spawn_test_server(TestServerState {
        data: Arc::clone(&payload),
        supports_range: false,
        throttle_first_range_ms: 0,
    })
    .await;

    let tmp = TempDir::new().unwrap();
    let engine = EngineHandle::start(
        tmp.path().join("test.redb"),
        tokio::runtime::Handle::current(),
    )
    .unwrap();
    let events = engine.subscribe();

    let id = engine
        .add_uri(
            vec![url],
            TaskOptions {
                dir: Some(tmp.path().to_path_buf()),
                out: Some("no_range.bin".into()),
                splits: Some(8),
                ..Default::default()
            },
        )
        .unwrap();

    let completed_path = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let EngineEvent::TaskCompleted { id: cid, path, .. } = events.recv().await.unwrap()
                && cid == id
            {
                return path;
            }
        }
    })
    .await
    .expect("timed out waiting for fallback download");

    let written = std::fs::read(&completed_path).unwrap();
    assert_eq!(sha256_bytes(&written), expected_hash);
    engine.shutdown_and_wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_restart_and_resume_preserves_integrity() {
    let payload = Arc::new(make_deterministic_payload(3 * 1024 * 1024));
    let expected_hash = sha256_bytes(&payload);

    let url = spawn_test_server(TestServerState {
        data: Arc::clone(&payload),
        supports_range: true,
        throttle_first_range_ms: 35,
    })
    .await;

    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("resume.redb");

    // 1. Start download, let it make progress, then pause and shut down engine.
    let task_id = {
        let engine = EngineHandle::start(&db_path, tokio::runtime::Handle::current()).unwrap();
        let events = engine.subscribe();
        let id = engine
            .add_uri(
                vec![url],
                TaskOptions {
                    dir: Some(tmp.path().to_path_buf()),
                    out: Some("resumable.bin".into()),
                    splits: Some(4),
                    max_download_limit: Some(1_500_000), // ~1.5 MB/s so pause catches mid-flight
                    ..Default::default()
                },
            )
            .unwrap();

        let completed_before_pause = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match events.recv().await.unwrap() {
                    EngineEvent::Tick(tick)
                        if tick
                            .updated_tasks
                            .iter()
                            .any(|t| t.id == id && t.completed_length > 0) =>
                    {
                        return false;
                    }
                    EngineEvent::TaskCompleted { id: cid, .. } if cid == id => return true,
                    EngineEvent::TaskError { id: eid, message } if eid == id => {
                        panic!("download failed before pause: {message}");
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for initial download progress");

        if !completed_before_pause {
            engine.pause(&id).unwrap();

            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    match events.recv().await.unwrap() {
                        EngineEvent::TaskPaused(pid) if pid == id => break,
                        EngineEvent::TaskCompleted { id: cid, .. } if cid == id => break,
                        EngineEvent::TaskError { id: eid, message } if eid == id => {
                            panic!("download failed while pausing: {message}");
                        }
                        _ => {}
                    }
                }
            })
            .await
            .expect("timed out waiting for pause");
        }

        engine.shutdown_and_wait().await;
        id
    };

    // 2. Restart engine from redb, resume task, and verify final SHA-256.
    let engine2 = EngineHandle::start(&db_path, tokio::runtime::Handle::current()).unwrap();
    let snap = engine2.get_task(&task_id).expect("task restored from redb");
    if snap.status != TaskStatus::Complete {
        let events = engine2.subscribe();
        engine2.unpause(&task_id).unwrap();
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match events.recv().await.unwrap() {
                    EngineEvent::TaskCompleted { id: cid, .. } if cid == task_id => break,
                    EngineEvent::TaskError { id: eid, message } if eid == task_id => {
                        panic!("resume failed: {message}");
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for resumed download");
    }

    let final_path = tmp.path().join("resumable.bin");
    let written = std::fs::read(&final_path).unwrap();
    assert_eq!(written.len(), payload.len());
    assert_eq!(sha256_bytes(&written), expected_hash);
    engine2.shutdown_and_wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bandwidth_limiter_throttles_throughput() {
    let payload = Arc::new(make_deterministic_payload(512 * 1024)); // 512 KiB
    let url = spawn_test_server(TestServerState {
        data: Arc::clone(&payload),
        supports_range: true,
        throttle_first_range_ms: 0,
    })
    .await;

    let tmp = TempDir::new().unwrap();
    let engine = EngineHandle::start(
        tmp.path().join("limit.redb"),
        tokio::runtime::Handle::current(),
    )
    .unwrap();
    let events = engine.subscribe();

    let start = Instant::now();
    let id = engine
        .add_uri(
            vec![url],
            TaskOptions {
                dir: Some(tmp.path().to_path_buf()),
                out: Some("throttled.bin".into()),
                splits: Some(2),
                // 256 KiB/s with initial burst of 256 KiB => remaining 256 KiB takes ~1.0s
                max_download_limit: Some(256 * 1024),
                ..Default::default()
            },
        )
        .unwrap();

    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let EngineEvent::TaskCompleted { id: cid, .. } = events.recv().await.unwrap()
                && cid == id
            {
                break;
            }
        }
    })
    .await
    .expect("timed out waiting for throttled download");

    let elapsed = start.elapsed();
    assert!(
        elapsed >= Duration::from_millis(750),
        "expected throttling >= 750ms, completed in {:?}",
        elapsed
    );

    let _ = HeaderValue::from_static("ok");
    engine.shutdown_and_wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sparse_file_preallocation_writes_tail_immediately() {
    use purrdl_core::writer::RandomAccessFile;

    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("sparse_128mb.purrdl");
    let size = 128 * 1024 * 1024u64; // 128 MiB

    let t0 = Instant::now();
    let raf = RandomAccessFile::open_or_create(&path, Some(size)).unwrap();
    let marker = bytes::Bytes::from_static(b"PURRDL-SPARSE-TAIL-OK");
    raf.write_all_at(size - marker.len() as u64, marker.clone())
        .await
        .unwrap();
    raf.sync_data().await.unwrap();
    drop(raf);

    let elapsed = t0.elapsed();
    let meta = std::fs::metadata(&path).unwrap();
    assert_eq!(meta.len(), size);

    // Read back exact tail bytes to confirm positional write accuracy.
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(&path).unwrap();
    f.seek(SeekFrom::Start(size - marker.len() as u64)).unwrap();
    let mut buf = vec![0u8; marker.len()];
    f.read_exact(&mut buf).unwrap();
    assert_eq!(buf.as_slice(), marker.as_ref());
    println!(
        "Sparse 128 MiB allocate + tail write completed in {:?}",
        elapsed
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tail_hedged_request_rescues_stalled_final_segment() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let payload = Arc::new(make_deterministic_payload(1024 * 1024)); // 1 MiB -> 4 x 256 KiB segments
    let expected_hash = sha256_bytes(&payload);
    let stalled_once = Arc::new(AtomicBool::new(false));

    struct HedgeState {
        data: Arc<Vec<u8>>,
        stalled_once: Arc<AtomicBool>,
    }

    let state = Arc::new(HedgeState {
        data: Arc::clone(&payload),
        stalled_once: Arc::clone(&stalled_once),
    });

    let app = Router::new()
        .route(
            "/hedge.bin",
            get(
                |State(st): State<Arc<HedgeState>>, headers: HeaderMap| async move {
                    let total = st.data.len();
                    if let Some(range_val) =
                        headers.get(header::RANGE).and_then(|v| v.to_str().ok())
                        && let Some(spec) = range_val.strip_prefix("bytes=")
                        && let Some((s, e)) = spec.split_once('-')
                        && let (Ok(start), Ok(end)) = (s.parse::<usize>(), e.parse::<usize>())
                        && start <= end
                        && end < total
                    {
                        // Deliberately hang the VERY FIRST request for the tail segment forever!
                        if end == total - 1
                            && start > 0
                            && !st.stalled_once.swap(true, Ordering::SeqCst)
                        {
                            let stream = futures_util::stream::pending::<
                                Result<bytes::Bytes, std::io::Error>,
                            >();
                            return Response::builder()
                                .status(StatusCode::PARTIAL_CONTENT)
                                .header(header::ACCEPT_RANGES, "bytes")
                                .header(
                                    header::CONTENT_RANGE,
                                    format!("bytes {start}-{end}/{total}"),
                                )
                                .header(header::CONTENT_LENGTH, (end - start + 1).to_string())
                                .body(Body::from_stream(stream))
                                .unwrap();
                        }

                        let slice = st.data[start..=end].to_vec();
                        return Response::builder()
                            .status(StatusCode::PARTIAL_CONTENT)
                            .header(header::ACCEPT_RANGES, "bytes")
                            .header(
                                header::CONTENT_RANGE,
                                format!("bytes {start}-{end}/{total}"),
                            )
                            .header(header::CONTENT_LENGTH, slice.len().to_string())
                            .body(Body::from(slice))
                            .unwrap();
                    }
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::ACCEPT_RANGES, "bytes")
                        .header(header::CONTENT_LENGTH, total.to_string())
                        .body(Body::from(st.data.as_ref().clone()))
                        .unwrap()
                },
            )
            .head(|State(st): State<Arc<HedgeState>>| async move {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CONTENT_LENGTH, st.data.len().to_string())
                    .body(Body::empty())
                    .unwrap()
            }),
        )
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let tmp = TempDir::new().unwrap();
    // Long 20s read timeout, but fast 350ms tail hedge delay -> MUST finish via hedge, not read timeout!
    let tuning = purrdl_core::WorkerTuning {
        read_stall_timeout: Duration::from_secs(20),
        tail_hedge_delay: Duration::from_millis(350),
        low_speed_grace: Duration::from_secs(10),
        min_speed_bps: 1024,
        ..Default::default()
    };
    let engine = EngineHandle::start_with_tuning(
        tmp.path().join("hedge.redb"),
        tokio::runtime::Handle::current(),
        tuning,
    )
    .unwrap();
    let mut cfg = engine.get_config();
    cfg.lazy_ramp_up = false;
    engine.update_config(cfg).unwrap();
    let events = engine.subscribe();

    let t0 = Instant::now();
    let id = engine
        .add_uri(
            vec![format!("http://{addr}/hedge.bin")],
            TaskOptions {
                dir: Some(tmp.path().to_path_buf()),
                out: Some("hedged.bin".into()),
                splits: Some(4),
                ..Default::default()
            },
        )
        .unwrap();

    let completed_path = tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            match events.recv().await.unwrap() {
                EngineEvent::TaskCompleted { id: cid, path, .. } if cid == id => return path,
                EngineEvent::TaskError { id: eid, message } if eid == id => {
                    panic!("hedged download failed: {message}");
                }
                _ => {}
            }
        }
    })
    .await
    .expect("tail hedge should rescue hung final segment well before 20s read timeout");

    let elapsed = t0.elapsed();
    assert!(
        stalled_once.load(Ordering::SeqCst),
        "tail segment should have hit the stall"
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "expected fast hedge rescue (< 10s, well before 20s read timeout), took {:?}",
        elapsed
    );

    let written = std::fs::read(&completed_path).unwrap();
    assert_eq!(sha256_bytes(&written), expected_hash);
    println!("Tail hedged rescue completed in {:?}", elapsed);
    engine.shutdown_and_wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adaptive_multi_mirror_fails_over_and_prefers_fast_mirror() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let payload = Arc::new(make_deterministic_payload(4 * 1024 * 1024));
    let expected_hash = sha256_bytes(&payload);
    let fast_hits = Arc::new(AtomicUsize::new(0));
    let slow_hits = Arc::new(AtomicUsize::new(0));

    struct MirrorState {
        data: Arc<Vec<u8>>,
        fast_hits: Arc<AtomicUsize>,
        slow_hits: Arc<AtomicUsize>,
    }

    let st = Arc::new(MirrorState {
        data: Arc::clone(&payload),
        fast_hits: Arc::clone(&fast_hits),
        slow_hits: Arc::clone(&slow_hits),
    });

    async fn serve_range_with_delay(
        data: &Arc<Vec<u8>>,
        headers: &HeaderMap,
        delay_ms: u64,
    ) -> Response {
        let total = data.len();
        if let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok())
            && let Some(spec) = range_val.strip_prefix("bytes=")
            && let Some((s, e)) = spec.split_once('-')
            && let (Ok(start), Ok(end)) = (s.parse::<usize>(), e.parse::<usize>())
            && start <= end
            && end < total
        {
            let slice = data[start..=end].to_vec();
            if delay_ms > 0 {
                let stream = async_stream_chunks(slice, 64 * 1024, delay_ms);
                return Response::builder()
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(
                        header::CONTENT_RANGE,
                        format!("bytes {start}-{end}/{total}"),
                    )
                    .header(header::CONTENT_LENGTH, (end - start + 1).to_string())
                    .body(Body::from_stream(stream))
                    .unwrap();
            }
            return Response::builder()
                .status(StatusCode::PARTIAL_CONTENT)
                .header(header::ACCEPT_RANGES, "bytes")
                .header(
                    header::CONTENT_RANGE,
                    format!("bytes {start}-{end}/{total}"),
                )
                .header(header::CONTENT_LENGTH, slice.len().to_string())
                .body(Body::from(slice))
                .unwrap();
        }
        Response::builder()
            .status(StatusCode::OK)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CONTENT_LENGTH, total.to_string())
            .body(Body::empty())
            .unwrap()
    }

    let app = Router::new()
        .route(
            "/dead.bin",
            get(|| async { StatusCode::SERVICE_UNAVAILABLE })
                .head(|| async { StatusCode::SERVICE_UNAVAILABLE }),
        )
        .route(
            "/slow.bin",
            get(
                |State(s): State<Arc<MirrorState>>, h: HeaderMap| async move {
                    s.slow_hits.fetch_add(1, Ordering::Relaxed);
                    serve_range_with_delay(&s.data, &h, 45).await
                },
            )
            .head(|State(s): State<Arc<MirrorState>>| async move {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CONTENT_LENGTH, s.data.len().to_string())
                    .body(Body::empty())
                    .unwrap()
            }),
        )
        .route(
            "/fast.bin",
            get(
                |State(s): State<Arc<MirrorState>>, h: HeaderMap| async move {
                    s.fast_hits.fetch_add(1, Ordering::Relaxed);
                    serve_range_with_delay(&s.data, &h, 0).await
                },
            )
            .head(|State(s): State<Arc<MirrorState>>| async move {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CONTENT_LENGTH, s.data.len().to_string())
                    .body(Body::empty())
                    .unwrap()
            }),
        )
        .with_state(st);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let tmp = TempDir::new().unwrap();
    let engine = EngineHandle::start(
        tmp.path().join("mirrors.redb"),
        tokio::runtime::Handle::current(),
    )
    .unwrap();
    let mut cfg = engine.get_config();
    cfg.lazy_ramp_up = false;
    engine.update_config(cfg).unwrap();
    let events = engine.subscribe();

    // First URL is DEAD (503), second is slow, third is fast!
    let id = engine
        .add_uri(
            vec![
                format!("http://{addr}/dead.bin"),
                format!("http://{addr}/slow.bin"),
                format!("http://{addr}/fast.bin"),
            ],
            TaskOptions {
                dir: Some(tmp.path().to_path_buf()),
                out: Some("mirrored.bin".into()),
                splits: Some(8),
                ..Default::default()
            },
        )
        .unwrap();

    let completed_path = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.unwrap() {
                EngineEvent::TaskCompleted { id: cid, path, .. } if cid == id => return path,
                EngineEvent::TaskError { id: eid, message } if eid == id => {
                    panic!("multi-mirror download failed: {message}");
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for multi-mirror download");

    let written = std::fs::read(&completed_path).unwrap();
    assert_eq!(sha256_bytes(&written), expected_hash);
    assert!(
        fast_hits.load(Ordering::Relaxed) >= slow_hits.load(Ordering::Relaxed),
        "expected fast mirror ({}) to serve at least as many segments as slow mirror ({})",
        fast_hits.load(Ordering::Relaxed),
        slow_hits.load(Ordering::Relaxed)
    );
    println!(
        "Multi-mirror hits: fast={}, slow={} (dead mirror auto-failed over)",
        fast_hits.load(Ordering::Relaxed),
        slow_hits.load(Ordering::Relaxed)
    );
    engine.shutdown_and_wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn file_conflict_policy_skip_rename_and_overwrite() {
    use purrdl_core::FileConflictPolicy;

    let remote_data = vec![0x5Au8; 32 * 1024];
    let url = spawn_test_server(TestServerState {
        data: Arc::new(remote_data.clone()),
        supports_range: true,
        throttle_first_range_ms: 0,
    })
    .await;

    let tmp = TempDir::new().unwrap();
    // `spawn_test_server` advertises `Content-Disposition: filename="verified_payload.bin"`.
    let existing = tmp.path().join("verified_payload.bin");
    std::fs::write(&existing, b"original-content").unwrap();

    let engine = EngineHandle::start(
        tmp.path().join("conflict.redb"),
        tokio::runtime::Handle::current(),
    )
    .unwrap();
    let events = engine.subscribe();

    // 1. Skip preserves existing file and emits TaskSkipped (proving Content-Disposition is respected)
    let skip_id = engine
        .add_uri(
            vec![url.clone()],
            TaskOptions {
                dir: Some(tmp.path().to_path_buf()),
                conflict_policy: Some(FileConflictPolicy::Skip),
                ..Default::default()
            },
        )
        .unwrap();

    let skipped_len = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await.unwrap() {
                EngineEvent::TaskSkipped {
                    id,
                    filename,
                    total_length,
                    ..
                } if id == skip_id => {
                    assert_eq!(filename, "verified_payload.bin");
                    return total_length;
                }
                EngineEvent::TaskCompleted { id, .. } if id == skip_id => {
                    panic!("expected TaskSkipped, got TaskCompleted");
                }
                EngineEvent::TaskError { id, message } if id == skip_id => {
                    panic!("skip task errored: {message}");
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for TaskSkipped");
    assert_eq!(skipped_len, b"original-content".len() as u64);
    assert_eq!(std::fs::read(&existing).unwrap(), b"original-content");

    // 2. Rename creates `verified_payload (1).bin` without touching original
    let rename_id = engine
        .add_uri(
            vec![url.clone()],
            TaskOptions {
                dir: Some(tmp.path().to_path_buf()),
                conflict_policy: Some(FileConflictPolicy::Rename),
                ..Default::default()
            },
        )
        .unwrap();

    let renamed_name = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await.unwrap() {
                EngineEvent::TaskCompleted { id, filename, .. } if id == rename_id => {
                    return filename;
                }
                EngineEvent::TaskError { id, message } if id == rename_id => {
                    panic!("rename task errored: {message}");
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for rename");
    assert_eq!(renamed_name, "verified_payload (1).bin");
    assert_eq!(
        std::fs::read(tmp.path().join("verified_payload (1).bin")).unwrap(),
        remote_data
    );
    assert_eq!(std::fs::read(&existing).unwrap(), b"original-content");

    // 3. Overwrite replaces original `verified_payload.bin`
    let overwrite_id = engine
        .add_uri(
            vec![url],
            TaskOptions {
                dir: Some(tmp.path().to_path_buf()),
                conflict_policy: Some(FileConflictPolicy::Overwrite),
                ..Default::default()
            },
        )
        .unwrap();

    let overwritten_name = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await.unwrap() {
                EngineEvent::TaskCompleted { id, filename, .. } if id == overwrite_id => {
                    return filename;
                }
                EngineEvent::TaskError { id, message } if id == overwrite_id => {
                    panic!("overwrite task errored: {message}");
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for overwrite");
    assert_eq!(overwritten_name, "verified_payload.bin");
    assert_eq!(std::fs::read(&existing).unwrap(), remote_data);

    engine.shutdown_and_wait().await;
}
