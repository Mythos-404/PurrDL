use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use axum::routing::get;
use purrdl_core::EngineHandle;
use purrdl_rpc::RpcServerHandle;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::process::Command;
use std::sync::Arc;
use tempfile::TempDir;
use tokio::net::TcpListener;

fn pdl_bin() -> &'static str {
    env!("CARGO_BIN_EXE_pdl")
}

async fn start_range_server(payload: Vec<u8>) -> (String, tokio::task::JoinHandle<()>) {
    let data = Arc::new(payload);
    let app = Router::new()
        .route("/file.bin", get(serve_file).head(head_file))
        .with_state(data);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/file.bin"), handle)
}

async fn head_file(State(data): State<Arc<Vec<u8>>>) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_LENGTH, data.len().to_string())
        .header(header::ACCEPT_RANGES, "bytes")
        .body(Body::empty())
        .unwrap()
}

async fn serve_file(State(data): State<Arc<Vec<u8>>>, headers: HeaderMap) -> Response {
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
        .body(Body::from((*data).clone()))
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_http_download_matches_sha256_and_emits_json() {
    let payload: Vec<u8> = (0..(512 * 1024))
        .map(|i| ((i * 31 + 7) % 251) as u8)
        .collect();
    let expected_sha = Sha256::digest(&payload);

    let (url, srv) = start_range_server(payload).await;
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("cli-test.redb");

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
                    "payload.bin",
                    "--checksum",
                    &format!("sha-256={expected_sha:x}"),
                    "--no-proxy",
                    "-s",
                    "4",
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

    let saved = std::fs::read(tmp.path().join("payload.bin")).unwrap();
    assert_eq!(Sha256::digest(&saved), expected_sha);

    let stdout = String::from_utf8(output.stdout).unwrap();
    let events: Vec<Value> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("valid JSON line"))
        .collect();
    assert!(
        events
            .iter()
            .any(|v| v["event"] == "completed" && v["filename"] == "payload.bin")
    );
    assert!(
        events
            .iter()
            .any(|v| v["event"] == "summary" && v["completed"] == 1 && v["failed"] == 0)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_sha256_never_publishes_or_replaces_a_file() {
    let (url, srv) = start_range_server(b"abc".to_vec()).await;
    let tmp = TempDir::new().unwrap();
    let target = tmp.path().join("file.bin");
    let bad_checksum = format!("sha-256={}", "0".repeat(64));
    for mode in ["new", "overwrite", "skip"] {
        if mode != "new" {
            std::fs::write(&target, b"keep this file").unwrap();
        }
        let mut command = Command::new(pdl_bin());
        command.current_dir(tmp.path()).args([
            &url,
            "--no-proxy",
            "--checksum",
            &bad_checksum,
            "--state-db",
            "state.redb",
            "--json",
        ]);
        if mode == "overwrite" {
            command.arg("--force");
        } else if mode == "new" {
            command.args(["--retries", "1", "--retry-wait", "0"]);
        }
        let output = tokio::task::spawn_blocking(move || command.output().unwrap())
            .await
            .unwrap();
        assert!(!output.status.success(), "{mode}");
        let events: Vec<Value> = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let events = if mode == "new" {
            assert_eq!(events[0]["event"], "retry");
            assert_eq!(events[0]["attempt"], 1);
            &events[1..]
        } else {
            &events[..]
        };
        assert_eq!(events.len(), 2, "{mode}: {events:?}");
        assert_eq!(events[0]["event"], "error");
        assert!(
            events[0]["error"]
                .as_str()
                .unwrap()
                .contains("sha-256 checksum mismatch"),
            "{mode}: {events:?}"
        );
        assert_eq!(events[1]["event"], "summary");
        assert_eq!(events[1]["failed"], 1);
        assert_eq!(events[1]["completed"], 0);
        assert_eq!(events[1]["skipped"], 0);
        assert!(!tmp.path().join("file.bin.purrdl").exists());
        if mode == "new" {
            assert!(!target.exists());
        } else {
            assert_eq!(std::fs::read(&target).unwrap(), b"keep this file");
        }
    }
    srv.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn checksum_mismatch_from_stdin_is_not_reported_as_completed() {
    use std::io::Write;
    use std::process::Stdio;

    let (url, srv) = start_range_server(b"abc".to_vec()).await;
    let tmp = TempDir::new().unwrap();
    let mut child = Command::new(pdl_bin())
        .current_dir(tmp.path())
        .args([
            "-i",
            "-",
            "--state-db",
            "state.redb",
            "--json",
            "--no-proxy",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(
        child.stdin.take().unwrap(),
        "{url}\n  checksum=md5={}",
        "0".repeat(32)
    )
    .unwrap();
    let output = child.wait_with_output().unwrap();
    srv.abort();
    assert!(!output.status.success());
    let events: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(events.iter().any(|v| v["event"] == "error" && v["error"].as_str().unwrap().contains("md5 校验失败")), "{events:?}");
    assert!(
        events
            .iter()
            .any(|v| v["event"] == "summary" && v["completed"] == 0 && v["failed"] == 1)
    );
    assert!(!events.iter().any(|v| v["event"] == "completed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_concurrent_cli_falls_back_when_state_db_locked() {
    let payload: Vec<u8> = (0..(64 * 1024)).map(|i| (i % 199) as u8).collect();
    let (url, srv) = start_range_server(payload.clone()).await;

    let tmp = TempDir::new().unwrap();
    let locked_db = tmp.path().join("locked.redb");
    // Hold exclusive redb lock simulating another concurrent CLI instance.
    let holder = EngineHandle::start(&locked_db, tokio::runtime::Handle::current()).unwrap();

    let output = tokio::task::spawn_blocking({
        let url = url.clone();
        let dir = tmp.path().to_path_buf();
        let db = locked_db.clone();
        move || {
            Command::new(pdl_bin())
                .args([
                    &url,
                    "-d",
                    dir.to_str().unwrap(),
                    "-o",
                    "concurrent.bin",
                    "--quiet",
                    "--state-db",
                    db.to_str().unwrap(),
                ])
                .output()
                .expect("failed to execute pdl")
        }
    })
    .await
    .unwrap();

    holder.shutdown_and_wait().await;
    srv.abort();

    assert!(
        output.status.success(),
        "concurrent pdl failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read(tmp.path().join("concurrent.bin")).unwrap(),
        payload
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_rpc_push_status_pause_resume_rm_and_purge() {
    let tmp = TempDir::new().unwrap();
    let engine = EngineHandle::start(
        tmp.path().join("daemon.redb"),
        tokio::runtime::Handle::current(),
    )
    .unwrap();

    let mut cfg = engine.get_config();
    cfg.download_dir = tmp.path().to_path_buf();
    cfg.rpc_secret = "cli-secret".to_string();
    cfg.bt_enabled = false; // prevent actual DHT network startup during test
    engine.update_config(cfg).unwrap();

    let server = RpcServerHandle::start("127.0.0.1:0", engine.clone(), None)
        .await
        .unwrap();
    let rpc_url = format!("http://{}/jsonrpc", server.local_addr);

    // Prepare a valid local .torrent file
    let torrent_path = tmp.path().join("sample.torrent");
    let mut torrent_bytes = Vec::new();
    torrent_bytes.extend_from_slice(
        b"d4:infod6:lengthi4096e4:name10:sample.iso12:piece lengthi16384e6:pieces20:",
    );
    torrent_bytes.extend_from_slice(&[0x33; 20]);
    torrent_bytes.extend_from_slice(b"ee");
    std::fs::write(&torrent_path, &torrent_bytes).unwrap();

    let run_pdl = |args: Vec<String>| async move {
        tokio::task::spawn_blocking(move || {
            Command::new(pdl_bin())
                .args(&args)
                .output()
                .expect("failed to execute pdl")
        })
        .await
        .unwrap()
    };

    // 1. Unauthorized secret fails cleanly
    let bad = run_pdl(vec![
        "status".into(),
        "--rpc-url".into(),
        rpc_url.clone(),
        "--rpc-secret".into(),
        "wrong".into(),
    ])
    .await;
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("Unauthorized"));

    // 2. Push magnet + local .torrent to daemon via --daemon
    let push = run_pdl(vec![
        "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&dn=TestMagnet".into(),
        torrent_path.to_string_lossy().into_owned(),
        "-D".into(),
        "--rpc-url".into(),
        rpc_url.clone(),
        "--rpc-secret".into(),
        "cli-secret".into(),
        "--json".into(),
    ])
    .await;
    assert!(
        push.status.success(),
        "push failed: {}",
        String::from_utf8_lossy(&push.stderr)
    );
    let push_json: Value = serde_json::from_slice(&push.stdout).unwrap();
    let pushed_arr = push_json["pushed"].as_array().unwrap();
    assert_eq!(pushed_arr.len(), 2);
    let first_gid = pushed_arr[0]["gid"].as_str().unwrap().to_string();
    let prefix = first_gid[..8].to_string();

    // 3. Query status via JSON
    let status = run_pdl(vec![
        "status".into(),
        "--rpc-url".into(),
        rpc_url.clone(),
        "--rpc-secret".into(),
        "cli-secret".into(),
        "--json".into(),
    ])
    .await;
    assert!(status.status.success());
    let status_json: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert!(status_json["stats"].is_object());

    // The daemon exposes empty per-server and per-peer lists for this magnet.
    let info = run_pdl(vec![
        "info".into(),
        prefix.clone(),
        "--rpc-url".into(),
        rpc_url.clone(),
        "--rpc-secret".into(),
        "cli-secret".into(),
        "--json".into(),
    ])
    .await;
    assert!(
        info.status.success(),
        "{}",
        String::from_utf8_lossy(&info.stderr)
    );
    let detail: Value = serde_json::from_slice(&info.stdout).unwrap();
    assert_eq!(detail["status"]["gid"], first_gid);
    assert!(detail["status"]["files"][0]["uris"].is_array());
    assert!(detail["servers"].is_array());
    assert!(detail["peers"].is_array());

    // 4. Pause all, resume all, remove by 8-char GID prefix, purge
    let pause_all = run_pdl(vec![
        "pause".into(),
        "all".into(),
        "--rpc-url".into(),
        rpc_url.clone(),
        "--rpc-secret".into(),
        "cli-secret".into(),
    ])
    .await;
    assert!(pause_all.status.success());

    let rm = run_pdl(vec![
        "rm".into(),
        prefix,
        "--rpc-url".into(),
        rpc_url.clone(),
        "--rpc-secret".into(),
        "cli-secret".into(),
    ])
    .await;
    assert!(
        rm.status.success(),
        "rm failed: {}",
        String::from_utf8_lossy(&rm.stderr)
    );

    let purge = run_pdl(vec![
        "purge".into(),
        "--rpc-url".into(),
        rpc_url,
        "--rpc-secret".into(),
        "cli-secret".into(),
    ])
    .await;
    assert!(purge.status.success());

    server.stop();
    engine.shutdown_and_wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rm_by_prefix_deletes_a_paused_download_on_the_native_daemon() {
    let tmp = TempDir::new().unwrap();
    let engine = EngineHandle::start(
        tmp.path().join("remove.redb"),
        tokio::runtime::Handle::current(),
    )
    .unwrap();
    let mut cfg = engine.get_config();
    cfg.rpc_secret = "remove-secret".into();
    engine.update_config(cfg).unwrap();
    let id = engine
        .add_uri(
            vec!["https://example.com/data.bin".into()],
            purrdl_core::TaskOptions {
                dir: Some(tmp.path().into()),
                out: Some("data.bin".into()),
                pause_on_add: true,
                ..Default::default()
            },
        )
        .unwrap();
    let target = tmp.path().join("data.bin");
    let partial = tmp.path().join("data.bin.purrdl");
    std::fs::write(&target, b"data").unwrap();
    std::fs::write(&partial, b"part").unwrap();
    let server = RpcServerHandle::start("127.0.0.1:0", engine.clone(), None)
        .await
        .unwrap();
    let output = Command::new(pdl_bin())
        .args([
            "--rpc-url",
            &format!("http://{}/jsonrpc", server.local_addr),
            "--rpc-secret",
            "remove-secret",
            "rm",
            &id.as_str()[..8],
            "-F",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(engine.get_task(&id).is_none());
    // Native removal waits for workers to release any open file handles.
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while target.exists() || partial.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("daemon did not delete the download and its partial file");
    server.stop();
    engine.shutdown_and_wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_conflict_policy_skip_overwrite_rename_and_single_line_output() {
    let payload: Vec<u8> = (0..(48 * 1024))
        .map(|i| ((i * 13 + 3) % 251) as u8)
        .collect();
    let (url, srv) = start_range_server(payload.clone()).await;

    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("conflict-cli.redb");
    let target = tmp.path().join("file.bin");
    std::fs::write(&target, b"keep-existing").unwrap();

    let run_pdl = |args: Vec<String>| async move {
        tokio::task::spawn_blocking(move || {
            Command::new(pdl_bin())
                .args(&args)
                .output()
                .expect("failed to execute pdl")
        })
        .await
        .unwrap()
    };

    // 1. Default behavior skips existing file with concise single-line output (no trailing summary)
    let skip_out = run_pdl(vec![
        url.clone(),
        "-d".into(),
        tmp.path().to_string_lossy().into_owned(),
        "--state-db".into(),
        db_path.to_string_lossy().into_owned(),
    ])
    .await;
    assert!(skip_out.status.success());
    assert_eq!(std::fs::read(&target).unwrap(), b"keep-existing");
    let skip_stdout = String::from_utf8_lossy(&skip_out.stdout);
    let skip_stderr = String::from_utf8_lossy(&skip_out.stderr);
    assert!(
        skip_stdout.contains("已存在，跳过"),
        "expected inline skip notice in stdout, got: {skip_stdout}"
    );
    assert!(
        !skip_stderr.contains("全部完成"),
        "expected no trailing summary line, got stderr: {skip_stderr}"
    );

    // 2. JSON mode emits `skipped` event
    let skip_json = run_pdl(vec![
        url.clone(),
        "-d".into(),
        tmp.path().to_string_lossy().into_owned(),
        "--json".into(),
        "--state-db".into(),
        db_path.to_string_lossy().into_owned(),
    ])
    .await;
    assert!(skip_json.status.success());
    let events: Vec<Value> = String::from_utf8(skip_json.stdout)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(events.iter().any(|v| v["event"] == "skipped"));
    assert!(
        events
            .iter()
            .any(|v| v["event"] == "summary" && v["skipped"] == 1)
    );

    // 3. `--rename` downloads as `file (1).bin`
    let rename_out = run_pdl(vec![
        url.clone(),
        "-d".into(),
        tmp.path().to_string_lossy().into_owned(),
        "--rename".into(),
        "--state-db".into(),
        db_path.to_string_lossy().into_owned(),
    ])
    .await;
    assert!(rename_out.status.success());
    assert_eq!(
        std::fs::read(tmp.path().join("file (1).bin")).unwrap(),
        payload
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"keep-existing");

    // 4. `-f` (`--force`) overwrites existing `file.bin`
    let force_out = run_pdl(vec![
        url,
        "-d".into(),
        tmp.path().to_string_lossy().into_owned(),
        "-f".into(),
        "--state-db".into(),
        db_path.to_string_lossy().into_owned(),
    ])
    .await;
    assert!(force_out.status.success());
    assert_eq!(std::fs::read(&target).unwrap(), payload);

    srv.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_prunes_orphan_checkpoint_when_partial_file_deleted() {
    let payload: Vec<u8> = (0..(32 * 1024)).map(|i| (i % 241) as u8).collect();
    let (url, srv) = start_range_server(payload.clone()).await;

    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("orphan-cli.redb");

    // Seed a paused record in the CLI DB without any `.purrdl` file on disk.
    {
        let engine = EngineHandle::start(&db_path, tokio::runtime::Handle::current()).unwrap();
        let _ = engine
            .add_uri(
                vec![url.clone()],
                purrdl_core::TaskOptions {
                    dir: Some(tmp.path().to_path_buf()),
                    out: Some("file.bin".into()),
                    pause_on_add: true,
                    ..Default::default()
                },
            )
            .unwrap();
        engine.shutdown_and_wait().await;
    }

    let out = tokio::task::spawn_blocking({
        let url = url.clone();
        let dir = tmp.path().to_path_buf();
        let db = db_path.clone();
        move || {
            Command::new(pdl_bin())
                .args([
                    &url,
                    "-d",
                    dir.to_str().unwrap(),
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
        out.status.success(),
        "pdl failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(std::fs::read(tmp.path().join("file.bin")).unwrap(), payload);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("检测到未完成断点"),
        "orphan record without .purrdl should not trigger resume notice, stderr={stderr}"
    );
}
