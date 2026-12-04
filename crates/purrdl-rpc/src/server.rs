use crate::methods::{RpcPushCallback, dispatch_request_with_hook};
use crate::protocol::{JsonRpcError, JsonRpcRequest, JsonRpcResponse};
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use purrdl_core::{EngineEvent, EngineHandle};
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tower_http::cors::CorsLayer;

#[derive(Clone)]
struct RpcState {
    engine: EngineHandle,
    on_wakeup: Option<Arc<dyn Fn() + Send + Sync>>,
    on_push: Option<Arc<RpcPushCallback>>,
}

#[derive(Deserialize)]
struct GetRpcQuery {
    method: Option<String>,
    id: Option<String>,
    params: Option<String>,
}

pub struct RpcServerHandle {
    pub local_addr: SocketAddr,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl RpcServerHandle {
    pub async fn start(
        listen_addr: &str,
        engine: EngineHandle,
        on_wakeup: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> std::io::Result<Self> {
        Self::start_with_push_hook(listen_addr, engine, on_wakeup, None).await
    }

    pub async fn start_with_push_hook(
        listen_addr: &str,
        engine: EngineHandle,
        on_wakeup: Option<Arc<dyn Fn() + Send + Sync>>,
        on_push: Option<Arc<RpcPushCallback>>,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind(listen_addr).await?;
        let local_addr = listener.local_addr()?;

        let state = RpcState {
            engine,
            on_wakeup,
            on_push,
        };
        let app = Router::new()
            .route("/jsonrpc", post(handle_post_rpc).get(handle_get_or_ws_rpc))
            .route("/_purrdl/wakeup", post(handle_wakeup))
            .layer(CorsLayer::permissive())
            .with_state(state);

        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        tokio::spawn(async move {
            let server = axum::serve(listener, app).with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            });
            if let Err(err) = server.await {
                tracing::error!("Aria2 JSON-RPC server error: {err}");
            }
        });

        tracing::info!("PurrDL Aria2 JSON-RPC server listening on http://{local_addr}/jsonrpc");
        Ok(Self {
            local_addr,
            shutdown_tx: Some(shutdown_tx),
        })
    }

    pub fn stop(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

async fn handle_wakeup(State(state): State<RpcState>) -> StatusCode {
    if let Some(ref cb) = state.on_wakeup {
        cb();
    }
    StatusCode::OK
}

async fn handle_post_rpc(State(state): State<RpcState>, body: String) -> Response {
    let parsed: Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(JsonRpcResponse::err(
                    Value::Null,
                    JsonRpcError::parse_error(err.to_string()),
                )),
            )
                .into_response();
        }
    };

    let on_push = state.on_push.as_deref();
    match parsed {
        Value::Array(items) => {
            let mut responses = Vec::with_capacity(items.len());
            for item in items {
                match serde_json::from_value::<JsonRpcRequest>(item) {
                    Ok(req) => {
                        responses.push(dispatch_request_with_hook(&state.engine, req, on_push))
                    }
                    Err(err) => responses.push(JsonRpcResponse::err(
                        Value::Null,
                        JsonRpcError::invalid_request(err.to_string()),
                    )),
                }
            }
            Json(responses).into_response()
        }
        other => match serde_json::from_value::<JsonRpcRequest>(other) {
            Ok(req) => {
                Json(dispatch_request_with_hook(&state.engine, req, on_push)).into_response()
            }
            Err(err) => (
                StatusCode::BAD_REQUEST,
                Json(JsonRpcResponse::err(
                    Value::Null,
                    JsonRpcError::invalid_request(err.to_string()),
                )),
            )
                .into_response(),
        },
    }
}

async fn handle_get_or_ws_rpc(
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
    Query(query): Query<GetRpcQuery>,
    State(state): State<RpcState>,
) -> Response {
    if let Ok(ws) = ws {
        return ws
            .on_upgrade(move |socket| handle_ws_connection(socket, state.engine, state.on_push));
    }

    let Some(method) = query.method else {
        return (
            StatusCode::BAD_REQUEST,
            Json(JsonRpcResponse::err(
                Value::Null,
                JsonRpcError::invalid_request("missing 'method' query parameter"),
            )),
        )
            .into_response();
    };

    let id = query.id.map(Value::String).unwrap_or(Value::Null);
    let params = match query.params {
        Some(encoded) if !encoded.is_empty() => {
            let decoded_bytes = base64::engine::general_purpose::STANDARD
                .decode(&encoded)
                .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(&encoded))
                .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(&encoded));

            match decoded_bytes
                .ok()
                .and_then(|b| serde_json::from_slice::<Vec<Value>>(&b).ok())
            {
                Some(p) => p,
                None => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(JsonRpcResponse::err(
                            id,
                            JsonRpcError::invalid_params("invalid base64 JSON params"),
                        )),
                    )
                        .into_response();
                }
            }
        }
        _ => Vec::new(),
    };

    let req = JsonRpcRequest {
        jsonrpc: Some("2.0".into()),
        id: Some(id),
        method,
        params,
    };
    Json(dispatch_request_with_hook(
        &state.engine,
        req,
        state.on_push.as_deref(),
    ))
    .into_response()
}

async fn handle_ws_connection(
    socket: WebSocket,
    engine: EngineHandle,
    on_push: Option<Arc<RpcPushCallback>>,
) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let events_rx = engine.subscribe();

    let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel::<Message>();

    let writer_task = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            if ws_tx.send(msg).await.is_err() {
                break;
            }
        }
    });

    let notif_tx = out_tx.clone();
    let notif_task = tokio::spawn(async move {
        while let Ok(ev) = events_rx.recv().await {
            let payload = match ev {
                EngineEvent::TaskStarted(id) => Some(json!({
                    "jsonrpc": "2.0",
                    "method": "aria2.onDownloadStart",
                    "params": [{ "gid": id.as_str() }]
                })),
                EngineEvent::TaskPaused(id) => Some(json!({
                    "jsonrpc": "2.0",
                    "method": "aria2.onDownloadPause",
                    "params": [{ "gid": id.as_str() }]
                })),
                EngineEvent::TaskCompleted { id, .. } | EngineEvent::TaskSkipped { id, .. } => {
                    Some(json!({
                        "jsonrpc": "2.0",
                        "method": "aria2.onDownloadComplete",
                        "params": [{ "gid": id.as_str() }]
                    }))
                }
                EngineEvent::TaskError { id, .. } => Some(json!({
                    "jsonrpc": "2.0",
                    "method": "aria2.onDownloadError",
                    "params": [{ "gid": id.as_str() }]
                })),
                _ => None,
            };
            if let Some(val) = payload
                && let Ok(text) = serde_json::to_string(&val)
                && notif_tx.send(Message::Text(text.into())).is_err()
            {
                break;
            }
        }
    });

    while let Some(Ok(msg)) = ws_rx.next().await {
        match msg {
            Message::Text(text) => {
                let reply_json = match serde_json::from_str::<Value>(&text) {
                    Ok(Value::Array(items)) => {
                        let hook = on_push.as_deref();
                        let resps: Vec<JsonRpcResponse> = items
                            .into_iter()
                            .map(
                                |item| match serde_json::from_value::<JsonRpcRequest>(item) {
                                    Ok(req) => dispatch_request_with_hook(&engine, req, hook),
                                    Err(err) => JsonRpcResponse::err(
                                        Value::Null,
                                        JsonRpcError::invalid_request(err.to_string()),
                                    ),
                                },
                            )
                            .collect();
                        serde_json::to_string(&resps).ok()
                    }
                    Ok(other) => {
                        let hook = on_push.as_deref();
                        let resp = match serde_json::from_value::<JsonRpcRequest>(other) {
                            Ok(req) => dispatch_request_with_hook(&engine, req, hook),
                            Err(err) => JsonRpcResponse::err(
                                Value::Null,
                                JsonRpcError::invalid_request(err.to_string()),
                            ),
                        };
                        serde_json::to_string(&resp).ok()
                    }
                    Err(err) => {
                        let resp = JsonRpcResponse::err(
                            Value::Null,
                            JsonRpcError::parse_error(err.to_string()),
                        );
                        serde_json::to_string(&resp).ok()
                    }
                };
                if let Some(text) = reply_json
                    && out_tx.send(Message::Text(text.into())).is_err()
                {
                    break;
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    notif_task.abort();
    drop(out_tx);
    let _ = writer_task.await;
}
