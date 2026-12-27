use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use purrdl_core::{EngineHandle, TaskId, TaskStatus};
use purrdl_rpc::RpcServerHandle;
use purrdl_rpc::mapper::{task_to_aria2_servers, task_to_aria2_status, task_to_aria2_uris};
use purrdl_rpc::methods::RpcShutdownCallback;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tempfile::TempDir;
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::Message;

const TOKEN: &str = "token:ariang";
const SHA256_ABC: &str = "sha-256=ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
const FIRST: &str = "https://one.example/data.bin";
const SECOND: &str = "https://two.example/data.bin";
const THIRD: &str = "https://three.example/data.bin";

struct Rpc {
    server: RpcServerHandle,
    engine: EngineHandle,
    client: reqwest::Client,
    tmp: TempDir,
}

impl Rpc {
    async fn start(shutdown: Option<Arc<RpcShutdownCallback>>) -> Self {
        let tmp = TempDir::new().unwrap();
        let engine = EngineHandle::start(
            tmp.path().join("test.redb"),
            tokio::runtime::Handle::current(),
        )
        .unwrap();
        let mut cfg = engine.get_config();
        cfg.rpc_secret = "ariang".into();
        cfg.download_dir = tmp.path().into();
        engine.update_config(cfg).unwrap();
        let server =
            RpcServerHandle::start_with_hooks("127.0.0.1:0", engine.clone(), None, None, shutdown)
                .await
                .unwrap();
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        Self {
            server,
            engine,
            client,
            tmp,
        }
    }

    async fn raw(&self, method: &str, params: Value) -> Value {
        let request = json!({"jsonrpc":"2.0", "id":17, "method":method, "params":params});
        let bytes = self
            .client
            .post(format!("http://{}/jsonrpc", self.server.local_addr))
            .header("content-type", "application/json")
            .body(request.to_string())
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        let response: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(response["id"], 17);
        response
    }

    async fn call(&self, method: &str, mut params: Value) -> Value {
        if !method.starts_with("system.") {
            params.as_array_mut().unwrap().insert(0, json!(TOKEN));
        }
        let mut response = self.raw(method, params).await;
        assert!(response.get("error").is_none(), "{method}: {response}");
        response["result"].take()
    }

    async fn paused(&self, url: &str) -> Value {
        self.call("aria2.addUri", json!([[url], {"pause":true}]))
            .await
    }
}

impl Drop for Rpc {
    fn drop(&mut self) {
        self.engine.shutdown();
    }
}

#[tokio::test]
async fn options_inherit_defaults_and_patch_only_supplied_fields() {
    let rpc = Rpc::start(None).await;
    let defaults = json!({
        "split":"6", "max-download-limit":"2M", "user-agent":"global-ua",
        "all-proxy":"http://proxy.example", "bt-tracker":"udp://one, , udp://two",
        "max-tries":"5", "retry-wait":7
    });
    assert_eq!(
        rpc.call("aria2.changeGlobalOption", json!([defaults]))
            .await,
        "OK"
    );
    let global = rpc.call("aria2.getGlobalOption", json!([])).await;
    assert_eq!(global["bt-tracker"], "udp://one,udp://two");
    assert_eq!(global["max-tries"], "5");
    assert_eq!(global["retry-wait"], "7");

    let gid = rpc
        .call(
            "aria2.addUri",
            json!([[FIRST], {
                "out":"custom.bin", "pause":"true", "allow-overwrite":"true",
                "checksum":SHA256_ABC, "select-file":"1,3-4", "header":"X-Test: yes"
            }]),
        )
        .await;
    let id = TaskId::from(gid.as_str().unwrap());
    let opts = rpc.engine.get_task(&id).unwrap().options;
    assert_eq!(opts.checksum.unwrap().to_aria2_string(), SHA256_ABC);
    assert_eq!(opts.selected_files, Some(vec![1, 3, 4]));
    assert_eq!(
        rpc.call("aria2.getOption", json!([gid])).await,
        json!({
            "dir":rpc.tmp.path(), "out":"custom.bin", "split":"6", "max-connection-per-server":"6",
            "max-download-limit":"2097152", "user-agent":"global-ua", "referer":"",
            "all-proxy":"http://proxy.example", "no-proxy":"false", "allow-overwrite":"true",
            "auto-file-renaming":"false", "pause":"true", "max-tries":"5", "retry-wait":"7",
            "bt-tracker":"udp://one,udp://two", "checksum":SHA256_ABC, "select-file":"1,3,4",
            "header":["X-Test: yes"]
        })
    );

    let patch = json!({
        "max-download-limit":"512K", "max-connection-per-server":4,
        "referer":"https://example.com/", "user-agent":"custom-ua", "all-proxy":"http://local.example",
        "select-file":"4-6,2,4", "checksum":format!("SHA1:{}", "F".repeat(40)),
        "max-tries":0, "retry-wait":"1", "header":["Cookie: k=v", "X-Time: 12:34"]
    });
    assert_eq!(
        rpc.call("aria2.changeOption", json!([gid, patch])).await,
        "OK"
    );
    let changed = rpc.call("aria2.getOption", json!([gid])).await;
    assert_eq!(changed["max-download-limit"], "524288");
    assert_eq!(changed["split"], "4");
    assert_eq!(changed["max-connection-per-server"], "4");
    assert_eq!(changed["max-tries"], "0");
    assert_eq!(changed["retry-wait"], "1");
    assert_eq!(changed["select-file"], "2,4,5,6");
    assert_eq!(changed["checksum"], format!("sha-1={}", "f".repeat(40)));
    for key in ["referer", "user-agent", "all-proxy", "header"] {
        assert_eq!(changed[key], patch[key]);
    }
    for bad in [
        json!({"checksum":"sha-256=abc", "split":1}),
        json!({"select-file":"0"}),
        json!({"select-file":"5-3"}),
        json!({"select-file":"1-9999999999"}),
    ] {
        assert_eq!(
            rpc.raw("aria2.changeOption", json!([TOKEN, gid, bad]))
                .await["error"]["code"],
            -32602
        );
    }
    assert_eq!(rpc.call("aria2.getOption", json!([gid])).await, changed);
    assert_eq!(
        rpc.raw(
            "aria2.addUri",
            json!([TOKEN, [FIRST], {"checksum":"bad", "pause":true}])
        )
        .await["error"]["code"],
        -32602
    );
    assert_eq!(rpc.engine.list_tasks().len(), 1);

    rpc.call(
        "aria2.changeOption",
        json!([gid, {"split":"2", "header":[], "select-file":"", "checksum":"", "user-agent":""}]),
    )
    .await;
    let cleared = rpc.call("aria2.getOption", json!([gid])).await;
    assert_eq!(cleared["user-agent"], "global-ua");
    assert_eq!(cleared["referer"], patch["referer"]);
    assert_eq!(cleared["split"], "2");
    for key in ["header", "select-file", "checksum"] {
        assert!(cleared.get(key).is_none());
    }
    assert_eq!(rpc.call("aria2.saveSession", json!([])).await, "OK");
}

#[tokio::test]
async fn mirrors_files_uri_edits_and_refresh_are_consistent() {
    let rpc = Rpc::start(None).await;
    let gid = rpc
        .call("aria2.addUri", json!([[FIRST, SECOND], {"pause":true}]))
        .await;
    let uris = rpc.call("aria2.getUris", json!([gid])).await;
    assert_eq!(
        uris,
        json!([{"uri":FIRST,"status":"waiting"},{"uri":SECOND,"status":"waiting"}])
    );
    let files = rpc.call("aria2.getFiles", json!([gid])).await;
    assert_eq!(
        files,
        json!([{
            "index":"1", "path":rpc.tmp.path().join("data.bin"), "length":"0",
            "completedLength":"0", "selected":"true", "uris":uris
        }])
    );
    assert_eq!(
        rpc.call("aria2.tellStatus", json!([gid, ["files"]])).await,
        json!({"files":files})
    );
    assert_eq!(
        rpc.call("aria2.getServers", json!([gid])).await,
        json!([{"index":"1", "servers":[
            {"uri":FIRST,"currentUri":FIRST,"downloadSpeed":"0"},
            {"uri":SECOND,"currentUri":SECOND,"downloadSpeed":"0"}
        ]}])
    );
    assert_eq!(rpc.call("aria2.getPeers", json!([gid])).await, json!([]));

    // Check live-only fields deterministically without depending on the sampling interval.
    let mut live = rpc
        .engine
        .get_task(&TaskId::from(gid.as_str().unwrap()))
        .unwrap();
    live.mirrors[0].active_workers = 1;
    live.mirrors[0].ewma_bps = 13579;
    live.mirrors[1].total_bytes = 10;
    live.verifying = true;
    let status = task_to_aria2_status(&live, None);
    assert_eq!(status["verifyIntegrityPending"], "true");
    assert!(status.get("verifiedLength").is_none());
    assert_eq!(
        task_to_aria2_uris(&live),
        json!([{"uri":FIRST,"status":"used"},{"uri":SECOND,"status":"used"}])
    );
    assert_eq!(
        task_to_aria2_servers(&live)[0]["servers"][0]["downloadSpeed"],
        "13579"
    );

    for params in [
        json!([TOKEN, gid, 0, [], []]),
        json!([TOKEN, gid, 1, [], [123]]),
        json!([TOKEN, gid, 1, [], [], -1]),
    ] {
        assert_eq!(
            rpc.raw("aria2.changeUri", params).await["error"]["code"],
            -32602
        );
    }
    assert_eq!(
        rpc.call("aria2.changeUri", json!([gid, 1, [FIRST], [THIRD], 0]))
            .await,
        json!([1, 1])
    );
    assert_eq!(
        rpc.call("aria2.changeUri", json!([gid, 1, [], [FIRST]]))
            .await,
        json!([0, 1])
    );
    let urls = rpc.call("aria2.getUris", json!([gid])).await;
    assert_eq!(urls[0]["uri"], THIRD);
    assert_eq!(urls[1]["uri"], SECOND);
    assert_eq!(urls[2]["uri"], FIRST);
    assert_eq!(
        rpc.call("purrdl.refreshUrl", json!([gid, SECOND])).await,
        "OK"
    );
    assert_eq!(
        rpc.call("aria2.getUris", json!([gid])).await,
        json!([{"uri":SECOND,"status":"waiting"}])
    );
    assert_eq!(
        rpc.call("purrdl.refreshUrl", json!([gid, [FIRST, SECOND]]))
            .await,
        "OK"
    );
    assert_eq!(rpc.call("aria2.getUris", json!([gid])).await, uris);
}

#[tokio::test]
async fn torrent_files_use_one_based_selection_and_full_paths() {
    let rpc = Rpc::start(None).await;
    let torrent = b"d4:infod5:filesld6:lengthi42e4:pathl3:sub5:a.bineed6:lengthi10e4:pathl5:b.bineee4:name4:pack12:piece lengthi16384e6:pieces20:01234567890123456789ee";
    let encoded = base64::engine::general_purpose::STANDARD.encode(torrent);
    let gid = rpc
        .call(
            "aria2.addTorrent",
            json!([encoded, [], {
                "pause":"true", "select-file":"2", "bt-tracker":"udp://a, ,https://b",
                "max-tries":"2", "retry-wait":"0"
            }]),
        )
        .await;
    let options = rpc.call("aria2.getOption", json!([gid])).await;
    assert_eq!(options["bt-tracker"], "udp://a,https://b");
    assert_eq!(options["max-tries"], "2");
    assert_eq!(options["retry-wait"], "0");
    let files = rpc.call("aria2.getFiles", json!([gid])).await;
    assert_eq!(
        files,
        json!([
            {"index":"1", "path":rpc.tmp.path().join("sub/a.bin"), "length":"42", "completedLength":"0", "selected":"false", "uris":[]},
            {"index":"2", "path":rpc.tmp.path().join("b.bin"), "length":"10", "completedLength":"0", "selected":"true", "uris":[]}
        ])
    );
    assert_eq!(
        rpc.call("aria2.tellStatus", json!([gid])).await["files"],
        files
    );
    rpc.call("aria2.changeOption", json!([gid, {"select-file":"1"}]))
        .await;
    let changed = rpc.call("aria2.getFiles", json!([gid])).await;
    assert_eq!(changed[0]["selected"], "true");
    assert_eq!(changed[1]["selected"], "false");
    assert_eq!(rpc.call("aria2.getServers", json!([gid])).await, json!([]));
    assert_eq!(rpc.call("aria2.getPeers", json!([gid])).await, json!([]));
    assert!(
        rpc.call("aria2.getUris", json!([gid])).await[0]["uri"]
            .as_str()
            .unwrap()
            .starts_with("magnet:")
    );
}

#[tokio::test]
async fn position_changes_are_zero_based_and_visible_in_tell_waiting() {
    let rpc = Rpc::start(None).await;
    let a = rpc.paused(FIRST).await;
    let b = rpc.paused(SECOND).await;
    let c = rpc.paused(THIRD).await;
    for (how, delta, expected) in [
        ("POS_SET", 1, 1),
        ("POS_CUR", -1, 0),
        ("POS_END", 0, 2),
        ("POS_END", -1, 1),
    ] {
        assert_eq!(
            rpc.call("aria2.changePosition", json!([a, delta, how]))
                .await,
            expected
        );
        let order = rpc.call("aria2.tellWaiting", json!([0, 3, ["gid"]])).await;
        assert_eq!(order[expected]["gid"], a);
    }
    assert_eq!(
        rpc.raw("aria2.changePosition", json!([TOKEN, a, 0, "wrong"]))
            .await["error"]["code"],
        -32602
    );
    assert_eq!(
        rpc.call("aria2.tellWaiting", json!([0, 3, ["gid"]])).await,
        json!([{"gid":b},{"gid":a},{"gid":c}])
    );
}

#[tokio::test]
async fn verified_download_is_deleted_only_with_explicit_delete_files() {
    let rpc = Rpc::start(None).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/abc.bin", listener.local_addr().unwrap());
    let app = axum::Router::new().route("/abc.bin", axum::routing::get(|| async { "abc" }));
    let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let gid = rpc
        .call(
            "aria2.addUri",
            json!([[url], {"checksum":SHA256_ABC, "no-proxy":"true", "max-tries":"0"}]),
        )
        .await;
    let id = TaskId::from(gid.as_str().unwrap());
    timeout(Duration::from_secs(5), async {
        loop {
            let task = rpc.engine.get_task(&id).unwrap();
            assert_ne!(task.status, TaskStatus::Error, "{:?}", task.error_message);
            if task.status == TaskStatus::Complete {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    http.abort();
    let status = rpc.call("aria2.tellStatus", json!([gid])).await;
    assert_eq!(status["verifiedLength"], "3");
    assert!(status.get("verifyIntegrityPending").is_none());
    let file = rpc.tmp.path().join("abc.bin");
    assert_eq!(std::fs::read(&file).unwrap(), b"abc");

    let keep = rpc.paused(FIRST).await;
    let kept = rpc.tmp.path().join("data.bin");
    std::fs::write(&kept, b"keep").unwrap();
    assert_eq!(rpc.call("purrdl.removeTask", json!([keep])).await, keep);
    assert_eq!(
        rpc.raw("purrdl.removeTask", json!([TOKEN, gid, "true"]))
            .await["error"]["code"],
        -32602
    );
    assert_eq!(rpc.call("purrdl.removeTask", json!([gid, true])).await, gid);
    assert!(rpc.engine.get_task(&id).is_none());
    timeout(Duration::from_secs(3), async {
        while file.exists() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(std::fs::read(&kept).unwrap(), b"keep");
    assert_eq!(rpc.call("aria2.shutdown", json!([])).await, "OK");
}

#[tokio::test]
async fn advertised_methods_require_tokens_and_shutdown_hooks_reach_multicall_and_ws() {
    let shutdowns = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&shutdowns);
    let rpc = Rpc::start(Some(Arc::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
    })))
    .await;
    let methods = rpc.call("system.listMethods", json!([])).await;
    for method in [
        "aria2.getOption",
        "aria2.changeOption",
        "aria2.getFiles",
        "aria2.getUris",
        "aria2.getServers",
        "aria2.getPeers",
        "aria2.changeUri",
        "aria2.changePosition",
        "aria2.saveSession",
        "aria2.shutdown",
        "aria2.forceShutdown",
        "purrdl.removeTask",
        "purrdl.refreshUrl",
    ] {
        assert!(
            methods.as_array().unwrap().contains(&json!(method)),
            "{method}"
        );
        assert_eq!(
            rpc.raw(method, json!([])).await["error"]["message"],
            "Unauthorized",
            "{method}"
        );
    }
    let result = rpc
        .call(
            "system.multicall",
            json!([[
                {"methodName":"aria2.forceShutdown", "params":["token:wrong"]},
                {"methodName":"aria2.shutdown", "params":[TOKEN]}
            ]]),
        )
        .await;
    assert_eq!(result[0]["message"], "Unauthorized");
    assert_eq!(result[1], json!(["OK"]));
    assert_eq!(shutdowns.load(Ordering::SeqCst), 1);
    let (mut ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/jsonrpc", rpc.server.local_addr))
            .await
            .unwrap();
    let batch =
        json!([{"jsonrpc":"2.0", "id":1, "method":"aria2.forceShutdown", "params":[TOKEN]}]);
    ws.send(Message::Text(batch.to_string().into()))
        .await
        .unwrap();
    let reply = timeout(Duration::from_secs(3), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let reply: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
    assert_eq!(reply[0]["result"], "OK");
    assert_eq!(shutdowns.load(Ordering::SeqCst), 2);
}
