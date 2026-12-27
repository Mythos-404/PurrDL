use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

const GID: &str = "1234567890abcdef";

/// Capture the wire format independently of which options the current daemon supports.
struct MockRpc {
    url: String,
    calls: Arc<Mutex<Vec<Value>>>,
}

impl MockRpc {
    async fn start(replies: Value) -> Self {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let requests = calls.clone();
        let app = Router::new().route(
            "/jsonrpc",
            post(move |Json(request): Json<Value>| {
                let method = request["method"].as_str().unwrap();
                let mut reply = replies.get(method).cloned().unwrap_or_else(|| {
                    let message = format!("No such method: {method}");
                    json!({"error": {"code": -32601, "message": message}})
                });
                reply["jsonrpc"] = json!("2.0");
                reply["id"] = request["id"].clone();
                requests.lock().unwrap().push(request);
                async move { Json(reply) }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/jsonrpc", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, calls }
    }

    fn run(&self, args: &[&str], input: &str) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_pdl"))
            .args(args)
            .args(["--rpc-url", &self.url, "--rpc-secret", "test"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    fn methods(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|c| c["method"].as_str().unwrap().to_string())
            .collect()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forwards_stdin_directives_and_flag_defaults_for_urls_and_torrents() {
    let mock =
        MockRpc::start(json!({"aria2.addUri":{"result":GID}, "aria2.addTorrent":{"result":GID}}))
            .await;
    let tmp = tempfile::tempdir().unwrap();
    let torrent = tmp.path().join("demo.torrent");
    std::fs::write(&torrent, b"demo").unwrap();
    let input = format!(
        "https://example.com/a\n  checksum=sha1:{}\n  select-file=4-5,1,5\n  bt-tracker=udp://d udp://e\n  max-download-limit=2K\n{}\n",
        "A".repeat(40),
        torrent.display()
    );
    let output = mock.run(
        &[
            "-D",
            "-i",
            "-",
            "--checksum",
            &"b".repeat(64),
            "--limit",
            "1M",
            "--select-file",
            "9,2-3,2",
            "--bt-tracker",
            "udp://a,udp://b",
            "--bt-tracker",
            "udp://c",
        ],
        &input,
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let single = mock.run(
        &["-D", "https://example.com/b", "--checksum", &"F".repeat(64)],
        "",
    );
    assert!(single.status.success());
    let calls = mock.calls.lock().unwrap();
    assert_eq!(
        calls[0]["params"][2],
        json!({
            "checksum": format!("sha-1={}", "a".repeat(40)), "select-file":"1,4,5",
            "bt-tracker":"udp://a,udp://b,udp://c,udp://d,udp://e", "max-download-limit":"2048"
        })
    );
    assert_eq!(
        calls[1]["params"][3],
        json!({
            "select-file":"2,3,9", "bt-tracker":"udp://a,udp://b,udp://c", "max-download-limit":"1048576"
        })
    );
    assert_eq!(
        calls[2]["params"][2]["checksum"],
        format!("sha-256={}", "f".repeat(64))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn info_preserves_raw_status_servers_and_peers() {
    let status = json!({"gid":GID, "status":"active", "infoHash":"abcd"});
    let servers =
        json!([{"index":"1", "servers":[{"uri":"https://mirror", "downloadSpeed":"500"}]}]);
    let peers = json!([{"ip":"127.0.0.1", "seeder":"true"}]);
    let mock = MockRpc::start(json!({
        "aria2.tellStatus":{"result":status}, "aria2.getServers":{"result":servers}, "aria2.getPeers":{"result":peers}
    })).await;
    let output = mock.run(&["--json", "info", GID], "");
    assert!(output.status.success());
    let detail: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        detail,
        json!({"status":status, "servers":servers, "peers":peers})
    );
    let human = mock.run(&["info", GID], "");
    let text = String::from_utf8(human.stdout).unwrap();
    assert!(
        human.status.success()
            && text.contains("Seeders: 1")
            && text.contains("https://mirror  ↓ 500 B/s"),
        "{text}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ambiguous_gid_across_queues_never_triggers_removal() {
    let mock = MockRpc::start(json!({
        "system.multicall": {"result": [
            [{}], [[{"gid": GID}]], [[]], [[{"gid":"1234567800000000"}]]
        ]}
    }))
    .await;
    let output = mock.run(&["rm", "12345678", "-F"], "");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("匹配到 2 个任务"));
    assert_eq!(mock.methods(), ["system.multicall"]);
    let calls = mock.calls.lock().unwrap();
    let stopped_params = &calls[0]["params"][0][3]["params"];
    assert!(stopped_params[2].as_i64().unwrap() > 20);
    assert_eq!(stopped_params[3], json!(["gid"]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rm_prefers_native_deletion_only_when_requested() {
    let mock =
        MockRpc::start(json!({"aria2.remove":{"result":GID}, "purrdl.removeTask":{"result":"OK"}}))
            .await;
    assert!(
        !mock
            .run(&["--checksum", "abc", "rm", GID], "")
            .status
            .success()
    );
    assert!(mock.methods().is_empty());
    assert!(mock.run(&["rm", GID], "").status.success());
    assert!(
        mock.run(&["rm", GID, "--delete-files"], "")
            .status
            .success()
    );
    assert_eq!(mock.methods(), ["aria2.remove", "purrdl.removeTask"]);
    assert_eq!(
        mock.calls.lock().unwrap()[1]["params"],
        json!(["token:test", GID, true])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rm_falls_back_for_stopped_tasks_and_removes_data_and_sidecars() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("out.bin");
    let partial = tmp.path().join("out.bin.purrdl");
    std::fs::write(&data, b"data").unwrap();
    std::fs::write(&partial, b"partial").unwrap();
    let mock = MockRpc::start(json!({
        "aria2.tellStatus":{"result":{"gid":GID, "status":"complete", "dir":tmp.path(), "files":[{"path":data}]}},
        "aria2.remove":{"error":{"code":1,"message":"already stopped"}},
        "aria2.removeDownloadResult":{"result":"OK"}
    })).await;
    let output = mock.run(&["rm", GID, "-F", "--json"], "");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(
        mock.methods(),
        [
            "purrdl.removeTask",
            "aria2.tellStatus",
            "aria2.remove",
            "aria2.removeDownloadResult"
        ]
    );
    assert!(!data.exists() && !partial.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rm_never_deletes_local_files_after_rpc_failure() {
    let unauthorized =
        MockRpc::start(json!({"purrdl.removeTask":{"error":{"code":1,"message":"Unauthorized"}}}))
            .await;
    assert!(!unauthorized.run(&["rm", GID, "-F"], "").status.success());
    assert_eq!(unauthorized.methods(), ["purrdl.removeTask"]);

    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("keep.bin");
    std::fs::write(&target, b"keep").unwrap();
    let mock = MockRpc::start(json!({
        "purrdl.removeTask":{"error":{"code":1,"message":"Method not found"}},
        "aria2.tellStatus":{"result":{"gid":GID, "status":"active", "dir":tmp.path(), "files":[{"path":"keep.bin"}]}},
        "aria2.remove":{"error":{"code":1,"message":"cannot remove"}}
    })).await;
    assert!(!mock.run(&["rm", GID, "-F"], "").status.success());
    assert_eq!(
        mock.methods(),
        ["purrdl.removeTask", "aria2.tellStatus", "aria2.remove"]
    );
    assert!(target.exists());
}
