mod common;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use axum::routing::get;
use common::{
    TestServerState, async_stream_chunks, make_deterministic_payload, sha256_bytes,
    spawn_test_server,
};
use purrdl_core::{EngineEvent, EngineHandle, TaskOptions};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::net::TcpListener;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn high_concurrency_16_worker_throughput_verification() {
    let size = 32 * 1024 * 1024usize; // 32 MiB
    let payload = Arc::new(make_deterministic_payload(size));
    let expected_hash = sha256_bytes(&payload);

    let url = spawn_test_server(TestServerState {
        data: Arc::clone(&payload),
        supports_range: true,
        throttle_first_range_ms: 0,
    })
    .await;

    let tmp = TempDir::new().unwrap();
    let engine = EngineHandle::start(
        tmp.path().join("bench.redb"),
        tokio::runtime::Handle::current(),
    )
    .unwrap();
    let mut cfg = engine.get_config();
    cfg.lazy_ramp_up = false;
    engine.update_config(cfg).unwrap();
    let events = engine.subscribe();

    let t0 = Instant::now();
    let id = engine
        .add_uri(
            vec![url],
            TaskOptions {
                dir: Some(tmp.path().to_path_buf()),
                out: Some("bench_32m.bin".into()),
                splits: Some(16),
                ..Default::default()
            },
        )
        .unwrap();

    let completed_path = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match events.recv().await.unwrap() {
                EngineEvent::TaskCompleted { id: cid, path, .. } if cid == id => return path,
                EngineEvent::TaskError { id: eid, message } if eid == id => {
                    panic!("16-worker download failed: {message}");
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for 32 MiB 16-worker download");

    let elapsed = t0.elapsed();
    let mb_per_sec = (size as f64 / (1024.0 * 1024.0)) / elapsed.as_secs_f64();
    let written = std::fs::read(&completed_path).unwrap();
    assert_eq!(sha256_bytes(&written), expected_hash);
    println!(
        "16-worker 32 MiB local HTTP/1.1 download + disk write: {:.1} MB/s ({:?})",
        mb_per_sec, elapsed
    );
    engine.shutdown_and_wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lazy_ramp_up_uses_single_connection_for_fast_small_file() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let payload = Arc::new(make_deterministic_payload(600 * 1024)); // 600 KiB
    let expected_hash = sha256_bytes(&payload);
    let get_hits = Arc::new(AtomicUsize::new(0));

    struct FastState {
        data: Arc<Vec<u8>>,
        get_hits: Arc<AtomicUsize>,
    }
    let st = Arc::new(FastState {
        data: Arc::clone(&payload),
        get_hits: Arc::clone(&get_hits),
    });

    let app = Router::new()
        .route(
            "/fast_small.bin",
            get(
                |State(s): State<Arc<FastState>>, headers: HeaderMap| async move {
                    let total = s.data.len();
                    if let Some(range_val) =
                        headers.get(header::RANGE).and_then(|v| v.to_str().ok())
                        && let Some(spec) = range_val.strip_prefix("bytes=")
                        && let Some((a, b)) = spec.split_once('-')
                        && let (Ok(start), Ok(end)) = (a.parse::<usize>(), b.parse::<usize>())
                        && start <= end
                        && end < total
                    {
                        if !(start == 0 && end == 0) {
                            s.get_hits.fetch_add(1, Ordering::SeqCst);
                        }
                        let slice = s.data[start..=end].to_vec();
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
                        .body(Body::from(s.data.as_ref().clone()))
                        .unwrap()
                },
            )
            .head(|State(s): State<Arc<FastState>>| async move {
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
        tmp.path().join("lazy_fast.redb"),
        tokio::runtime::Handle::current(),
    )
    .unwrap();
    assert!(
        engine.get_config().lazy_ramp_up,
        "lazy mode enabled by default"
    );
    let events = engine.subscribe();

    let id = engine
        .add_uri(
            vec![format!("http://{addr}/fast_small.bin")],
            TaskOptions {
                dir: Some(tmp.path().to_path_buf()),
                out: Some("fast_small.bin".into()),
                splits: Some(16),
                ..Default::default()
            },
        )
        .unwrap();

    let completed_path = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let EngineEvent::TaskCompleted { id: cid, path, .. } = events.recv().await.unwrap()
                && cid == id
            {
                return path;
            }
        }
    })
    .await
    .expect("timed out waiting for lazy fast download");

    let hits = get_hits.load(Ordering::SeqCst);
    assert_eq!(
        hits, 1,
        "lazy mode should finish a blazing 600 KiB file on 1 connection without extra handshakes (got {hits})"
    );
    let written = std::fs::read(&completed_path).unwrap();
    assert_eq!(sha256_bytes(&written), expected_hash);
    println!("Lazy fast 600 KiB file completed with exactly {hits} Range GET request");
    engine.shutdown_and_wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lazy_ramp_up_progressively_scales_on_throttled_connections() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let payload = Arc::new(make_deterministic_payload(4 * 1024 * 1024)); // 4 MiB
    let expected_hash = sha256_bytes(&payload);
    let get_hits = Arc::new(AtomicUsize::new(0));

    struct SlowPerConn {
        data: Arc<Vec<u8>>,
        get_hits: Arc<AtomicUsize>,
    }
    let st = Arc::new(SlowPerConn {
        data: Arc::clone(&payload),
        get_hits: Arc::clone(&get_hits),
    });

    let app = Router::new()
        .route(
            "/throttled.bin",
            get(
                |State(s): State<Arc<SlowPerConn>>, headers: HeaderMap| async move {
                    s.get_hits.fetch_add(1, Ordering::SeqCst);
                    let total = s.data.len();
                    if let Some(range_val) =
                        headers.get(header::RANGE).and_then(|v| v.to_str().ok())
                        && let Some(spec) = range_val.strip_prefix("bytes=")
                        && let Some((a, b)) = spec.split_once('-')
                        && let (Ok(start), Ok(end)) = (a.parse::<usize>(), b.parse::<usize>())
                        && start <= end
                        && end < total
                    {
                        let slice = s.data[start..=end].to_vec();
                        // Each TCP connection is throttled (~1.6 MB/s) so adding workers scales throughput!
                        let stream = async_stream_chunks(slice, 64 * 1024, 40);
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
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::ACCEPT_RANGES, "bytes")
                        .header(header::CONTENT_LENGTH, total.to_string())
                        .body(Body::empty())
                        .unwrap()
                },
            )
            .head(|State(s): State<Arc<SlowPerConn>>| async move {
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
    let tuning = purrdl_core::WorkerTuning {
        ramp_up_interval: Duration::from_millis(180),
        ..Default::default()
    };
    let engine = EngineHandle::start_with_tuning(
        tmp.path().join("lazy_scale.redb"),
        tokio::runtime::Handle::current(),
        tuning,
    )
    .unwrap();
    let events = engine.subscribe();

    let id = engine
        .add_uri(
            vec![format!("http://{addr}/throttled.bin")],
            TaskOptions {
                dir: Some(tmp.path().to_path_buf()),
                out: Some("lazy_scaled.bin".into()),
                splits: Some(8),
                ..Default::default()
            },
        )
        .unwrap();

    let mut max_observed_segments = 0usize;
    let completed_path = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.unwrap() {
                EngineEvent::Tick(tick) => {
                    if let Some(t) = tick.updated_tasks.iter().find(|t| t.id == id) {
                        max_observed_segments = max_observed_segments.max(t.segments.len());
                    }
                }
                EngineEvent::TaskCompleted { id: cid, path, .. } if cid == id => return path,
                EngineEvent::TaskError { id: eid, message } if eid == id => {
                    panic!("lazy scaled download failed: {message}");
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for lazy scaled download");

    let snap = engine.get_task(&id).unwrap();
    assert!(
        max_observed_segments >= 3,
        "expected lazy ramp-up to progressively bisect into >= 3 segments, got {max_observed_segments}"
    );
    assert!(
        snap.segments.is_empty(),
        "completed task should clear segments to free RAM"
    );
    let written = std::fs::read(&completed_path).unwrap();
    assert_eq!(sha256_bytes(&written), expected_hash);
    println!(
        "Lazy progressive ramp-up scaled to {max_observed_segments} segments ({} GETs)",
        get_hits.load(Ordering::SeqCst)
    );
    engine.shutdown_and_wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lazy_ramp_up_auto_brakes_on_429_rate_limit() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let payload = Arc::new(make_deterministic_payload(2 * 1024 * 1024)); // 2 MiB
    let expected_hash = sha256_bytes(&payload);
    let active_conns = Arc::new(AtomicUsize::new(0));
    let rejected_429 = Arc::new(AtomicUsize::new(0));
    let total_reqs = Arc::new(AtomicUsize::new(0));

    struct LimitState {
        data: Arc<Vec<u8>>,
        active_conns: Arc<AtomicUsize>,
        rejected_429: Arc<AtomicUsize>,
        total_reqs: Arc<AtomicUsize>,
    }
    let st = Arc::new(LimitState {
        data: Arc::clone(&payload),
        active_conns: Arc::clone(&active_conns),
        rejected_429: Arc::clone(&rejected_429),
        total_reqs: Arc::clone(&total_reqs),
    });

    struct ConnGuard(Arc<AtomicUsize>);
    impl Drop for ConnGuard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    let app = Router::new()
        .route(
            "/strict_429.bin",
            get(
                |State(s): State<Arc<LimitState>>, headers: HeaderMap| async move {
                    s.total_reqs.fetch_add(1, Ordering::SeqCst);
                    let prev = s.active_conns.fetch_add(1, Ordering::SeqCst);
                    if prev >= 2 {
                        s.active_conns.fetch_sub(1, Ordering::SeqCst);
                        s.rejected_429.fetch_add(1, Ordering::SeqCst);
                        return Response::builder()
                            .status(StatusCode::TOO_MANY_REQUESTS)
                            .body(Body::from("rate limit exceeded"))
                            .unwrap();
                    }

                    let guard = ConnGuard(Arc::clone(&s.active_conns));
                    let total = s.data.len();
                    if let Some(range_val) =
                        headers.get(header::RANGE).and_then(|v| v.to_str().ok())
                        && let Some(spec) = range_val.strip_prefix("bytes=")
                        && let Some((a, b)) = spec.split_once('-')
                        && let (Ok(start), Ok(end)) = (a.parse::<usize>(), b.parse::<usize>())
                        && start <= end
                        && end < total
                    {
                        let slice = s.data[start..=end].to_vec();
                        let stream = futures_util::stream::unfold(
                            (slice, 0usize, guard),
                            |(buf, pos, guard)| async move {
                                if pos >= buf.len() {
                                    drop(guard);
                                    return None;
                                }
                                tokio::time::sleep(Duration::from_millis(30)).await;
                                let next_end = (pos + 64 * 1024).min(buf.len());
                                let chunk = bytes::Bytes::copy_from_slice(&buf[pos..next_end]);
                                Some((Ok::<_, std::io::Error>(chunk), (buf, next_end, guard)))
                            },
                        );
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
                    drop(guard);
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::ACCEPT_RANGES, "bytes")
                        .header(header::CONTENT_LENGTH, total.to_string())
                        .body(Body::empty())
                        .unwrap()
                },
            )
            .head(|State(s): State<Arc<LimitState>>| async move {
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
    let tuning = purrdl_core::WorkerTuning {
        ramp_up_interval: Duration::from_millis(120),
        ..Default::default()
    };
    let engine = EngineHandle::start_with_tuning(
        tmp.path().join("lazy_429.redb"),
        tokio::runtime::Handle::current(),
        tuning,
    )
    .unwrap();
    let events = engine.subscribe();

    // Ask for 16 splits on a server that strictly rejects > 2 concurrent connections with 429!
    let id = engine
        .add_uri(
            vec![format!("http://{addr}/strict_429.bin")],
            TaskOptions {
                dir: Some(tmp.path().to_path_buf()),
                out: Some("polite_429.bin".into()),
                splits: Some(16),
                ..Default::default()
            },
        )
        .unwrap();

    let completed_path = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.unwrap() {
                EngineEvent::TaskCompleted { id: cid, path, .. } if cid == id => return path,
                EngineEvent::TaskError { id: eid, message } if eid == id => {
                    panic!("429 auto-brake download failed: {message}");
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for 429 auto-brake download");

    let reqs = total_reqs.load(Ordering::SeqCst);
    let rej = rejected_429.load(Ordering::SeqCst);
    assert!(
        rej >= 1,
        "server should have emitted at least one 429 to trigger brake"
    );
    assert!(
        reqs < 12,
        "auto-brake should prevent spawning all 16 workers (got {reqs} total requests, {rej} 429s)"
    );
    let written = std::fs::read(&completed_path).unwrap();
    assert_eq!(sha256_bytes(&written), expected_hash);
    println!("Lazy 429 auto-brake completed cleanly: total_reqs={reqs}, 429s={rej}");
    engine.shutdown_and_wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn heuristic_learns_host_429_cap_and_avoids_429_on_second_download() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let payload = Arc::new(make_deterministic_payload(2 * 1024 * 1024)); // 2 MiB
    let expected_hash = sha256_bytes(&payload);
    let active_conns = Arc::new(AtomicUsize::new(0));
    let rejected_429 = Arc::new(AtomicUsize::new(0));

    struct HostLimitState {
        data: Arc<Vec<u8>>,
        active_conns: Arc<AtomicUsize>,
        rejected_429: Arc<AtomicUsize>,
    }
    let st = Arc::new(HostLimitState {
        data: Arc::clone(&payload),
        active_conns: Arc::clone(&active_conns),
        rejected_429: Arc::clone(&rejected_429),
    });

    struct Guard(Arc<AtomicUsize>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    let app = Router::new()
        .route(
            "/learned.bin",
            get(
                |State(s): State<Arc<HostLimitState>>, headers: HeaderMap| async move {
                    let total = s.data.len();
                    if let Some(range_val) =
                        headers.get(header::RANGE).and_then(|v| v.to_str().ok())
                        && let Some(spec) = range_val.strip_prefix("bytes=")
                        && let Some((a, b)) = spec.split_once('-')
                        && let (Ok(start), Ok(end)) = (a.parse::<usize>(), b.parse::<usize>())
                        && start <= end
                        && end < total
                    {
                        if start == 0 && end == 0 {
                            return Response::builder()
                                .status(StatusCode::PARTIAL_CONTENT)
                                .header(header::ACCEPT_RANGES, "bytes")
                                .header(header::CONTENT_RANGE, format!("bytes 0-0/{total}"))
                                .header(header::CONTENT_LENGTH, "1")
                                .body(Body::from(vec![s.data[0]]))
                                .unwrap();
                        }

                        let prev = s.active_conns.fetch_add(1, Ordering::SeqCst);
                        if prev >= 2 {
                            s.active_conns.fetch_sub(1, Ordering::SeqCst);
                            s.rejected_429.fetch_add(1, Ordering::SeqCst);
                            return Response::builder()
                                .status(StatusCode::TOO_MANY_REQUESTS)
                                .body(Body::from("too many connections"))
                                .unwrap();
                        }
                        let guard = Guard(Arc::clone(&s.active_conns));
                        let slice = s.data[start..=end].to_vec();
                        let stream = futures_util::stream::unfold(
                            (slice, 0usize, guard),
                            |(buf, pos, guard)| async move {
                                if pos >= buf.len() {
                                    drop(guard);
                                    return None;
                                }
                                tokio::time::sleep(Duration::from_millis(25)).await;
                                let next_end = (pos + 64 * 1024).min(buf.len());
                                let chunk = bytes::Bytes::copy_from_slice(&buf[pos..next_end]);
                                Some((Ok::<_, std::io::Error>(chunk), (buf, next_end, guard)))
                            },
                        );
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
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::ACCEPT_RANGES, "bytes")
                        .header(header::CONTENT_LENGTH, total.to_string())
                        .body(Body::empty())
                        .unwrap()
                },
            ),
        )
        .with_state(st);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let tmp = TempDir::new().unwrap();
    let tuning = purrdl_core::WorkerTuning {
        ramp_up_interval: Duration::from_millis(120),
        ..Default::default()
    };
    let engine = EngineHandle::start_with_tuning(
        tmp.path().join("host_learn.redb"),
        tokio::runtime::Handle::current(),
        tuning,
    )
    .unwrap();
    let events = engine.subscribe();

    // Download #1: Auto heuristic (splits = None) discovers 429 limit and saves HostProfile in redb!
    let id1 = engine
        .add_uri(
            vec![format!("http://{addr}/learned.bin")],
            TaskOptions {
                dir: Some(tmp.path().to_path_buf()),
                out: Some("run1.bin".into()),
                splits: None,
                heuristic_override: Some(true),
                ..Default::default()
            },
        )
        .unwrap();

    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let EngineEvent::TaskCompleted { id: cid, .. } = events.recv().await.unwrap()
                && cid == id1
            {
                break;
            }
        }
    })
    .await
    .expect("run 1 timed out");

    let profiles = engine.list_host_profiles();
    assert_eq!(
        profiles.len(),
        1,
        "host profile should be persisted in redb"
    );
    assert!(
        profiles[0].rate_limit_cap.is_some(),
        "learned host profile should record 429 rate_limit_cap"
    );
    let cap = profiles[0].rate_limit_cap.unwrap();
    assert!(cap <= 2, "learned cap should be <= 2, got {cap}");

    // Reset 429 counter and run Download #2 from the SAME host!
    rejected_429.store(0, Ordering::SeqCst);
    let id2 = engine
        .add_uri(
            vec![format!("http://{addr}/learned.bin")],
            TaskOptions {
                dir: Some(tmp.path().to_path_buf()),
                out: Some("run2.bin".into()),
                splits: None,
                heuristic_override: Some(true),
                ..Default::default()
            },
        )
        .unwrap();

    let path2 = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let EngineEvent::TaskCompleted { id: cid, path, .. } = events.recv().await.unwrap()
                && cid == id2
            {
                return path;
            }
        }
    })
    .await
    .expect("run 2 timed out");

    assert_eq!(
        rejected_429.load(Ordering::SeqCst),
        0,
        "second download from learned host should hit ZERO 429 rejections!"
    );
    assert_eq!(sha256_bytes(&std::fs::read(&path2).unwrap()), expected_hash);

    // Clearing host profiles works cleanly.
    assert_eq!(engine.clear_host_profiles().unwrap(), 1);
    assert!(engine.list_host_profiles().is_empty());
    println!("Per-host heuristic learning verified: learned cap={cap}, 2nd run 429s=0");
    engine.shutdown_and_wait().await;
}
