use crate::auth::verify_and_strip_token;
use crate::mapper::{
    apply_aria2_global_options, config_to_aria2_options, parse_aria2_task_patch, stats_to_aria2,
    task_to_aria2_files, task_to_aria2_options, task_to_aria2_servers, task_to_aria2_status,
    task_to_aria2_uris, try_parse_aria2_task_options,
};
use crate::protocol::{JsonRpcError, JsonRpcRequest, JsonRpcResponse};
use base64::Engine as _;
use purrdl_core::{EngineHandle, QueuePositionHow, TaskId, TaskOptions, TaskSnapshot};
use serde::Deserialize;
use serde_json::{Value, json};
use std::num::NonZeroUsize;

pub const SUPPORTED_METHODS: &[&str] = &[
    "aria2.addUri",
    "aria2.addTorrent",
    "aria2.remove",
    "aria2.forceRemove",
    "aria2.pause",
    "aria2.pauseAll",
    "aria2.forcePause",
    "aria2.forcePauseAll",
    "aria2.unpause",
    "aria2.unpauseAll",
    "aria2.tellStatus",
    "aria2.tellActive",
    "aria2.tellWaiting",
    "aria2.tellStopped",
    "aria2.getOption",
    "aria2.changeOption",
    "aria2.getFiles",
    "aria2.getUris",
    "aria2.getServers",
    "aria2.getPeers",
    "aria2.changeUri",
    "aria2.changePosition",
    "aria2.getGlobalOption",
    "aria2.changeGlobalOption",
    "aria2.getGlobalStat",
    "aria2.purgeDownloadResult",
    "aria2.removeDownloadResult",
    "aria2.getVersion",
    "aria2.getSessionInfo",
    "aria2.saveSession",
    "aria2.shutdown",
    "aria2.forceShutdown",
    "purrdl.removeTask",
    "purrdl.refreshUrl",
    "system.multicall",
    "system.listMethods",
];

pub type RpcPushCallback = dyn Fn(TaskId) + Send + Sync;
pub type RpcShutdownCallback = dyn Fn() + Send + Sync;

pub fn dispatch_request(engine: &EngineHandle, req: JsonRpcRequest) -> JsonRpcResponse {
    dispatch_request_with_hook(engine, req, None)
}

pub fn dispatch_request_with_hook(
    engine: &EngineHandle,
    req: JsonRpcRequest,
    on_push: Option<&RpcPushCallback>,
) -> JsonRpcResponse {
    dispatch_request_with_hooks(engine, req, on_push, None)
}

pub fn dispatch_request_with_hooks(
    engine: &EngineHandle,
    req: JsonRpcRequest,
    on_push: Option<&RpcPushCallback>,
    on_shutdown: Option<&RpcShutdownCallback>,
) -> JsonRpcResponse {
    let id = req.id.unwrap_or(Value::Null);
    match dispatch_inner(engine, &req.method, &req.params, on_push, on_shutdown) {
        Ok(result) => JsonRpcResponse::ok(id, result),
        Err(err) => JsonRpcResponse::err(id, err),
    }
}

fn dispatch_inner(
    engine: &EngineHandle,
    method: &str,
    raw_params: &[Value],
    on_push: Option<&RpcPushCallback>,
    on_shutdown: Option<&RpcShutdownCallback>,
) -> Result<Value, JsonRpcError> {
    // `system.*` methods do not carry a top-level Aria2 token parameter.
    match method {
        "system.listMethods" => {
            return Ok(Value::Array(
                SUPPORTED_METHODS
                    .iter()
                    .map(|m| Value::String((*m).to_string()))
                    .collect(),
            ));
        }
        "system.multicall" => {
            return handle_multicall(engine, raw_params, on_push, on_shutdown);
        }
        _ => {}
    }

    let cfg = engine.get_config();
    let params = verify_and_strip_token(&cfg.rpc_secret, raw_params)?;

    match method {
        "aria2.addUri" => handle_add_uri(engine, params, on_push),
        "aria2.addTorrent" => handle_add_torrent(engine, params, on_push),
        "aria2.tellStatus" => {
            let task = req_task(engine, params)?;
            let keys = parse_keys_param(params.get(1));
            Ok(task_to_aria2_status(&task, keys.as_deref()))
        }
        "aria2.getOption" => Ok(task_to_aria2_options(&req_task(engine, params)?, &cfg)),
        "aria2.changeOption" => {
            let gid = req_gid(params)?;
            let Some(Value::Object(map)) = params.get(1) else {
                return Err(JsonRpcError::invalid_params("expected options object"));
            };
            engine.update_task_options(&gid, parse_aria2_task_patch(map)?)?;
            Ok(json!("OK"))
        }
        "aria2.getFiles" => Ok(task_to_aria2_files(&req_task(engine, params)?)),
        "aria2.getUris" => Ok(task_to_aria2_uris(&req_task(engine, params)?)),
        "aria2.getServers" => Ok(task_to_aria2_servers(&req_task(engine, params)?)),
        "aria2.getPeers" => {
            // The engine exposes peer counts but not individual peer addresses.
            req_task(engine, params)?;
            Ok(json!([]))
        }
        "aria2.changeUri" => {
            let gid = req_gid(params)?;
            let file_index: NonZeroUsize = param(params, 1, "fileIndex")?;
            let del_uris: Vec<String> = param(params, 2, "delUris")?;
            let add_uris: Vec<String> = param(params, 3, "addUris")?;
            let position = param(params, 4, "position")?;
            let counts =
                engine.change_uris(&gid, file_index.get(), &del_uris, &add_uris, position)?;
            Ok(json!(counts))
        }
        "aria2.changePosition" => {
            let gid = req_gid(params)?;
            let pos = param(params, 1, "pos")?;
            let how = match param::<&str>(params, 2, "how")? {
                "POS_SET" => QueuePositionHow::Set,
                "POS_CUR" => QueuePositionHow::Cur,
                "POS_END" => QueuePositionHow::End,
                _ => {
                    return Err(JsonRpcError::invalid_params(
                        "expected POS_SET, POS_CUR or POS_END",
                    ));
                }
            };
            Ok(json!(engine.change_position(&gid, pos, how)?))
        }
        "purrdl.refreshUrl" => {
            let gid = req_gid(params)?;
            let urls = match params.get(1) {
                Some(Value::String(url)) => vec![url.clone()],
                _ => param(params, 1, "newUris")?,
            };
            engine.refresh_task_url(&gid, urls)?;
            Ok(json!("OK"))
        }
        "aria2.tellActive" => {
            let keys = parse_keys_param(params.first());
            let list = engine
                .tell_active()
                .iter()
                .map(|t| task_to_aria2_status(t, keys.as_deref()))
                .collect();
            Ok(Value::Array(list))
        }
        "aria2.tellWaiting" => handle_tell_paged(engine.tell_waiting(), params),
        "aria2.tellStopped" => handle_tell_paged(engine.tell_stopped(), params),
        "aria2.pause" | "aria2.forcePause" => {
            let gid = req_gid(params)?;
            engine.pause(&gid)?;
            Ok(json!(gid.as_str()))
        }
        "aria2.pauseAll" | "aria2.forcePauseAll" => {
            engine.pause_all()?;
            Ok(json!("OK"))
        }
        "aria2.unpause" => {
            let gid = req_gid(params)?;
            engine.unpause(&gid)?;
            Ok(json!(gid.as_str()))
        }
        "aria2.unpauseAll" => {
            engine.unpause_all()?;
            Ok(json!("OK"))
        }
        "aria2.remove"
        | "aria2.forceRemove"
        | "aria2.removeDownloadResult"
        | "purrdl.removeTask" => {
            let gid = req_gid(params)?;
            let delete_files = method == "purrdl.removeTask"
                && param::<Option<bool>>(params, 1, "deleteFiles")?.unwrap_or(false);
            engine.remove(&gid, delete_files)?;
            Ok(json!(gid.as_str()))
        }
        "aria2.purgeDownloadResult" => {
            engine.purge_stopped()?;
            Ok(json!("OK"))
        }
        "aria2.getGlobalStat" => Ok(stats_to_aria2(&engine.global_stats())),
        "aria2.getGlobalOption" => Ok(config_to_aria2_options(&cfg)),
        "aria2.changeGlobalOption" => {
            let Some(Value::Object(map)) = params.first() else {
                return Err(JsonRpcError::invalid_params("expected options object"));
            };
            let mut cfg = cfg;
            apply_aria2_global_options(&mut cfg, map);
            engine.update_config(cfg)?;
            Ok(json!("OK"))
        }
        // Changes are already committed to redb by the engine.
        "aria2.saveSession" => Ok(json!("OK")),
        "aria2.shutdown" | "aria2.forceShutdown" => {
            if let Some(cb) = on_shutdown {
                cb();
            } else {
                engine.shutdown();
            }
            Ok(json!("OK"))
        }
        "aria2.getVersion" => Ok(json!({
            "version": "1.37.0",
            "enabledFeatures": [
                "Async DNS",
                "BitTorrent",
                "DHT",
                "GZip",
                "HTTPS",
                "Message Digest",
                "PurrDL"
            ]
        })),
        "aria2.getSessionInfo" => Ok(json!({
            "sessionId": "purrdl-session-01"
        })),
        other => Err(JsonRpcError::method_not_found(other)),
    }
}

fn handle_multicall(
    engine: &EngineHandle,
    raw_params: &[Value],
    on_push: Option<&RpcPushCallback>,
    on_shutdown: Option<&RpcShutdownCallback>,
) -> Result<Value, JsonRpcError> {
    let Some(Value::Array(calls)) = raw_params.first() else {
        return Err(JsonRpcError::invalid_params(
            "system.multicall expects an array of call objects",
        ));
    };

    let mut results = Vec::with_capacity(calls.len());
    for call in calls {
        let Some(obj) = call.as_object() else {
            results.push(json!({"code": -32600, "message": "Invalid call object"}));
            continue;
        };
        let Some(method) = obj.get("methodName").and_then(|v| v.as_str()) else {
            results.push(json!({"code": -32600, "message": "Missing methodName"}));
            continue;
        };
        let sub_params = obj
            .get("params")
            .and_then(|v| v.as_array())
            .map(Vec::as_slice)
            .unwrap_or_default();

        match dispatch_inner(engine, method, sub_params, on_push, on_shutdown) {
            // Aria2 / XML-RPC multicall wraps each successful return value in a 1-element array!
            Ok(val) => results.push(Value::Array(vec![val])),
            Err(err) => results.push(json!({
                "code": err.code,
                "message": err.message,
            })),
        }
    }

    Ok(Value::Array(results))
}

fn handle_add_uri(
    engine: &EngineHandle,
    params: &[Value],
    on_push: Option<&RpcPushCallback>,
) -> Result<Value, JsonRpcError> {
    let uris: Vec<String> = param(params, 0, "uris")?;
    if uris.is_empty() {
        return Err(JsonRpcError::invalid_params("URI array must not be empty"));
    }

    let options = match params.get(1) {
        Some(Value::Object(map)) => try_parse_aria2_task_options(map)?,
        _ => TaskOptions::default(),
    };

    let gid = engine.add_uri(uris, options)?;
    if let Some(cb) = on_push {
        cb(gid.clone());
    }
    Ok(json!(gid.as_str()))
}

fn handle_add_torrent(
    engine: &EngineHandle,
    params: &[Value],
    on_push: Option<&RpcPushCallback>,
) -> Result<Value, JsonRpcError> {
    let Some(b64_raw) = params.first().and_then(|v| v.as_str()) else {
        return Err(JsonRpcError::invalid_params(
            "first argument must be a base64-encoded .torrent string",
        ));
    };

    let compact: String = b64_raw.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&compact)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(&compact))
        .map_err(|e| JsonRpcError::invalid_params(format!("invalid base64 torrent: {e}")))?;

    // Aria2 signature is `addTorrent(torrent, [uris], [options], [position])`.
    // Also accept options in slot 1 if a caller omitted the optional `uris` array.
    let options = match (params.get(2), params.get(1)) {
        (Some(Value::Object(map)), _) | (_, Some(Value::Object(map))) => {
            try_parse_aria2_task_options(map)?
        }
        _ => TaskOptions::default(),
    };

    let gid = engine.add_torrent(bytes, options)?;
    if let Some(cb) = on_push {
        cb(gid.clone());
    }
    Ok(json!(gid.as_str()))
}

// Missing arguments deserialize as null, so only Option<T> parameters are optional.
fn param<'a, T: Deserialize<'a>>(
    params: &'a [Value],
    index: usize,
    name: &str,
) -> Result<T, JsonRpcError> {
    T::deserialize(params.get(index).unwrap_or(&Value::Null))
        .map_err(|err| JsonRpcError::invalid_params(format!("invalid {name}: {err}")))
}

fn req_task(engine: &EngineHandle, params: &[Value]) -> Result<TaskSnapshot, JsonRpcError> {
    let gid = req_gid(params)?;
    engine
        .get_task(&gid)
        .ok_or_else(|| JsonRpcError::internal(format!("GID {gid} is not found")))
}

fn handle_tell_paged(tasks: Vec<TaskSnapshot>, params: &[Value]) -> Result<Value, JsonRpcError> {
    let offset = params.first().and_then(|v| v.as_i64()).unwrap_or(0);
    let num = params.get(1).and_then(|v| v.as_u64()).unwrap_or(100) as usize;
    let keys = parse_keys_param(params.get(2));

    let total = tasks.len();
    let sliced: Vec<Value> = if offset >= 0 {
        let start = (offset as usize).min(total);
        tasks
            .into_iter()
            .skip(start)
            .take(num)
            .map(|t| task_to_aria2_status(&t, keys.as_deref()))
            .collect()
    } else {
        // Negative offset in Aria2 counts backward from the end and reverses order.
        let abs = (-offset) as usize;
        if abs > total {
            Vec::new()
        } else {
            let end_idx = total - abs;
            tasks[..=end_idx]
                .iter()
                .rev()
                .take(num)
                .map(|t| task_to_aria2_status(t, keys.as_deref()))
                .collect()
        }
    };

    Ok(Value::Array(sliced))
}

fn req_gid(params: &[Value]) -> Result<TaskId, JsonRpcError> {
    let Some(s) = params.first().and_then(|v| v.as_str()) else {
        return Err(JsonRpcError::invalid_params("missing GID string parameter"));
    };
    Ok(TaskId::from(s))
}

fn parse_keys_param(val: Option<&Value>) -> Option<Vec<String>> {
    let arr = val?.as_array()?;
    let keys: Vec<String> = arr
        .iter()
        .filter_map(|v| v.as_str().map(|s| s.to_string()))
        .collect();
    if keys.is_empty() { None } else { Some(keys) }
}
