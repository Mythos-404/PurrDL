use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use purrdl_core::EngineHandle;
use purrdl_rpc::RpcServerHandle;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_tungstenite::tungstenite::Message;

async fn post_json(client: &reqwest::Client, url: &str, payload: &Value) -> Value {
    let text = client
        .post(url)
        .header("content-type", "application/json")
        .body(serde_json::to_string(payload).unwrap())
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    serde_json::from_str(&text).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn aria2_jsonrpc_http_post_get_auth_and_multicall() {
    let tmp = TempDir::new().unwrap();
    let engine = EngineHandle::start(
        tmp.path().join("rpc.redb"),
        tokio::runtime::Handle::current(),
    )
    .unwrap();

    // Configure an RPC secret to verify Aria2 `token:` authentication.
    let mut cfg = engine.get_config();
    cfg.download_dir = tmp.path().to_path_buf();
    cfg.rpc_secret = "meow-secret".to_string();
    engine.update_config(cfg).unwrap();

    let server = RpcServerHandle::start("127.0.0.1:0", engine.clone(), None)
        .await
        .unwrap();
    let endpoint = format!("http://{}/jsonrpc", server.local_addr);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. Unauthorized without token
    let unauth = post_json(
        &client,
        &endpoint,
        &json!({
            "jsonrpc": "2.0",
            "id": "1",
            "method": "aria2.getVersion",
            "params": []
        }),
    )
    .await;
    assert_eq!(unauth["error"]["code"], 1);
    assert_eq!(unauth["error"]["message"], "Unauthorized");

    // 2. Authorized getVersion
    let ver = post_json(
        &client,
        &endpoint,
        &json!({
            "jsonrpc": "2.0",
            "id": "2",
            "method": "aria2.getVersion",
            "params": ["token:meow-secret"]
        }),
    )
    .await;
    assert_eq!(ver["result"]["version"], "1.37.0");

    // 3. addUri with pause=true and custom filename/header
    let add_res = post_json(
        &client,
        &endpoint,
        &json!({
            "jsonrpc": "2.0",
            "id": "3",
            "method": "aria2.addUri",
            "params": [
                "token:meow-secret",
                ["https://example.com/archive.tar.gz"],
                {
                    "out": "custom.tar.gz",
                    "pause": "true",
                    "split": "8",
                    "header": ["Cookie: sid=123", "X-Test: PurrDL"]
                }
            ]
        }),
    )
    .await;
    let gid = add_res["result"]
        .as_str()
        .expect("GID returned")
        .to_string();
    assert_eq!(gid.len(), 16);

    // 4. system.multicall (used heavily by AriaNg / Aria2 Explorer)
    let multi = post_json(
        &client,
        &endpoint,
        &json!({
            "jsonrpc": "2.0",
            "id": "4",
            "method": "system.multicall",
            "params": [[
                {
                    "methodName": "aria2.tellStatus",
                    "params": ["token:meow-secret", gid, ["gid", "status"]]
                },
                {
                    "methodName": "aria2.getGlobalStat",
                    "params": ["token:meow-secret"]
                }
            ]]
        }),
    )
    .await;
    assert_eq!(multi["result"][0][0]["status"], "paused");
    assert!(multi["result"][0][0].get("totalLength").is_none());
    assert_eq!(multi["result"][1][0]["numWaiting"], "1");

    // 5. HTTP GET with base64 params
    let params_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(&json!(["token:meow-secret"])).unwrap());
    let get_text = client
        .get(format!(
            "{endpoint}?method=aria2.getGlobalStat&id=5&params={params_b64}"
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let get_res: Value = serde_json::from_str(&get_text).unwrap();
    assert_eq!(get_res["result"]["numWaiting"], "1");

    // 6. WebSocket JSON-RPC
    let ws_url = format!("ws://{}/jsonrpc", server.local_addr);
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    ws.send(Message::Text(
        json!({
            "jsonrpc": "2.0",
            "id": "ws-1",
            "method": "aria2.remove",
            "params": ["token:meow-secret", gid]
        })
        .to_string()
        .into(),
    ))
    .await
    .unwrap();
    let msg = ws.next().await.unwrap().unwrap();
    let ws_resp: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
    assert_eq!(ws_resp["id"], "ws-1");
    assert_eq!(ws_resp["result"], gid);

    server.stop();
    engine.shutdown();
}
