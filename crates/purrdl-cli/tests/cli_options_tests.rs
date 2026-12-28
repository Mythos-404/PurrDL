use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use axum::routing::get;
use purrdl_core::EngineHandle;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;
use tokio::net::TcpListener;

fn pdl_bin() -> &'static str {
    env!("CARGO_BIN_EXE_pdl")
}

#[test]
fn generates_offline_completions_for_powershell_and_bash() {
    for (shell, marker) in [
        (
            "powershell",
            "Register-ArgumentCompleter -Native -CommandName 'pdl'",
        ),
        ("bash", "_pdl()"),
    ] {
        let output = Command::new(pdl_bin())
            .args(["completions", shell])
            .env("PURRDL_RPC_URL", "http://127.0.0.1:0/unreachable")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{shell}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let script = String::from_utf8(output.stdout).unwrap();
        for keyword in [
            marker,
            "--checksum",
            "--select-file",
            "--bt-tracker",
            "--delete-files",
        ] {
            assert!(script.contains(keyword), "{shell} missing {keyword}");
        }
    }
}

#[test]
fn rejects_bad_options_before_creating_state_or_contacting_rpc() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("unexpected.redb");
    for daemon in [false, true] {
        for (name, value) in [("--checksum", "md5=abc"), ("--select-file", "1,0")] {
            let mut cmd = Command::new(pdl_bin());
            if daemon {
                cmd.args(["--daemon", "--rpc-url", "http://127.0.0.1:0/unreachable"]);
            }
            let output = cmd
                .args(["https://example.com/file.bin", name, value, "--state-db"])
                .arg(&db)
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success());
            assert!(stderr.contains(&format!("错误: {name}:")), "{stderr}");
            assert!(!db.exists());
        }
    }
}

struct InspectState {
    payload_a: Vec<u8>,
    payload_b: Vec<u8>,
    flaky_attempts: AtomicUsize,
}

async fn start_inspect_server(
    payload_a: Vec<u8>,
    payload_b: Vec<u8>,
) -> (String, tokio::task::JoinHandle<()>) {
    let state = Arc::new(InspectState {
        payload_a,
        payload_b,
        flaky_attempts: AtomicUsize::new(0),
    });
    let app = Router::new()
        .route("/a.bin", get(serve_a))
        .route("/b.bin", get(serve_b))
        .route("/flaky.bin", get(serve_flaky))
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}

async fn serve_a(State(state): State<Arc<InspectState>>, headers: HeaderMap) -> Response {
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let cookie = headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let referer = headers
        .get(header::REFERER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    if ua != "ScoopTestAgent/1.0" || !cookie.contains("sid=scoop42") || referer != "https://ref.a/"
    {
        return Response::builder()
            .status(StatusCode::FORBIDDEN)
            .body(Body::from(format!(
                "bad headers: ua={ua} cookie={cookie} referer={referer}"
            )))
            .unwrap();
    }
    serve_bytes(&state.payload_a, &headers)
}

async fn serve_b(State(state): State<Arc<InspectState>>, headers: HeaderMap) -> Response {
    let token = headers
        .get("x-custom-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if token != "secret-b" {
        return Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .body(Body::from("missing custom header"))
            .unwrap();
    }
    serve_bytes(&state.payload_b, &headers)
}

async fn serve_flaky(State(state): State<Arc<InspectState>>, headers: HeaderMap) -> Response {
    let n = state.flaky_attempts.fetch_add(1, Ordering::SeqCst);
    if n == 0 {
        return Response::builder()
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .body(Body::from("transient 500"))
            .unwrap();
    }
    serve_bytes(&state.payload_a, &headers)
}

fn serve_bytes(data: &[u8], headers: &HeaderMap) -> Response {
    let total = data.len();
    if let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok())
        && let Some(spec) = range_val.strip_prefix("bytes=")
        && let Some((s, e)) = spec.split_once('-')
    {
        let start: usize = s.parse().unwrap_or(0);
        let end: usize = if e.is_empty() {
            total.saturating_sub(1)
        } else {
            e.parse().unwrap_or(total.saturating_sub(1)).min(total - 1)
        };
        let slice = data[start..=end].to_vec();
        return Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_LENGTH, slice.len().to_string())
            .header(header::ACCEPT_RANGES, "bytes")
            .header(
                header::CONTENT_RANGE,
                format!("bytes {start}-{end}/{total}"),
            )
            .body(Body::from(slice))
            .unwrap();
    }

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_LENGTH, total.to_string())
        .header(header::ACCEPT_RANGES, "bytes")
        .body(Body::from(data.to_vec()))
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn indented_input_file_with_scoop_filenames_cookies_and_no_proxy() {
    let payload_a: Vec<u8> = (0..(96 * 1024))
        .map(|i| ((i * 17 + 1) % 251) as u8)
        .collect();
    let payload_b: Vec<u8> = (0..(64 * 1024))
        .map(|i| ((i * 29 + 5) % 251) as u8)
        .collect();
    let (base, srv) = start_inspect_server(payload_a.clone(), payload_b.clone()).await;

    let tmp = TempDir::new().unwrap();
    let cache_dir = tmp.path().join("scoop_cache");
    let db_path = tmp.path().join("scoop-cli.redb");
    let list_path = tmp.path().join("app.pdl.txt");

    let list_content = format!(
        "{base}/a.bin\n    dir={}\n    out=demo#1.0.0#https_example_a.bin\n    referer=https://ref.a/\n{base}/b.bin\n    dir={}\n    out=demo#1.0.0#https_example_b.bin\n    header=X-Custom-Token: secret-b\n",
        cache_dir.display(),
        cache_dir.display(),
    );
    std::fs::write(&list_path, list_content).unwrap();

    let output = tokio::task::spawn_blocking({
        let list = list_path.clone();
        let db = db_path.clone();
        move || {
            Command::new(pdl_bin())
                .args([
                    "-i",
                    list.to_str().unwrap(),
                    "-A",
                    "ScoopTestAgent/1.0",
                    "-b",
                    "sid=scoop42",
                    "--no-proxy",
                    "--max-splits",
                    "4",
                    "--timeout",
                    "15",
                    "--json",
                    "--state-db",
                    db.to_str().unwrap(),
                ])
                .output()
                .expect("failed to execute pdl")
        }
    })
    .await
    .unwrap();

    srv.abort();
    assert!(
        output.status.success(),
        "pdl failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let saved_a = std::fs::read(cache_dir.join("demo#1.0.0#https_example_a.bin")).unwrap();
    let saved_b = std::fs::read(cache_dir.join("demo#1.0.0#https_example_b.bin")).unwrap();
    assert_eq!(Sha256::digest(&saved_a), Sha256::digest(&payload_a));
    assert_eq!(Sha256::digest(&saved_b), Sha256::digest(&payload_b));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retries_transient_failure_and_supports_no_resume() {
    let payload: Vec<u8> = (0..(32 * 1024)).map(|i| (i % 233) as u8).collect();
    let (base, srv) = start_inspect_server(payload.clone(), vec![1, 2, 3]).await;
    let url = format!("{base}/flaky.bin");

    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("retry-cli.redb");

    // Seed a paused record WITH a partial `.purrdl` file on disk so `--no-resume` must discard it.
    {
        let engine = EngineHandle::start(&db_path, tokio::runtime::Handle::current()).unwrap();
        let _ = engine
            .add_uri(
                vec![url.clone()],
                purrdl_core::TaskOptions {
                    dir: Some(tmp.path().to_path_buf()),
                    out: Some("flaky.bin".into()),
                    pause_on_add: true,
                    ..Default::default()
                },
            )
            .unwrap();
        engine.shutdown_and_wait().await;
    }
    std::fs::write(tmp.path().join("flaky.bin.purrdl"), b"stale-partial").unwrap();

    let output = tokio::task::spawn_blocking({
        let url = url.clone();
        let dir = tmp.path().to_path_buf();
        let db = db_path.clone();
        move || {
            Command::new(pdl_bin())
                .args([
                    &url,
                    "-d",
                    dir.to_str().unwrap(),
                    "-o",
                    "flaky.bin",
                    "--no-resume",
                    "--retries",
                    "2",
                    "--retry-wait",
                    "0",
                    "--json",
                    "--state-db",
                    db.to_str().unwrap(),
                ])
                .output()
                .expect("failed to execute pdl")
        }
    })
    .await
    .unwrap();

    srv.abort();
    assert!(
        output.status.success(),
        "pdl retry failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    assert_eq!(
        std::fs::read(tmp.path().join("flaky.bin")).unwrap(),
        payload
    );
    let events: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("valid json event"))
        .collect();
    assert!(
        events
            .iter()
            .any(|v| v["event"] == "retry" && v["attempt"] == 1),
        "expected retry event, got: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|v| v["event"] == "completed" && v["filename"] == "flaky.bin"),
        "expected completed event, got: {events:?}"
    );
}
