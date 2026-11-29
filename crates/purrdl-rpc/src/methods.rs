use crate::auth::verify_and_strip_token;
use crate::mapper::{
    apply_aria2_global_options, config_to_aria2_options, parse_aria2_task_options, stats_to_aria2,
    task_to_aria2_status,
};
use crate::protocol::{JsonRpcError, JsonRpcRequest, JsonRpcResponse};
use purrdl_core::{EngineHandle, TaskId, TaskOptions, TaskSnapshot};
use serde_json::{Value, json};

pub const SUPPORTED_METHODS: &[&str] = &[
    "aria2.addUri",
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
    "aria2.getGlobalOption",
    "aria2.changeGlobalOption",
    "aria2.getGlobalStat",
    "aria2.purgeDownloadResult",
    "aria2.removeDownloadResult",
    "aria2.getVersion",
    "aria2.getSessionInfo",
    "system.multicall",
    "system.listMethods",
];

pub fn dispatch_request(engine: &EngineHandle, req: JsonRpcRequest) -> JsonRpcResponse {
    let id = req.id.clone().unwrap_or(Value::Null);
    match dispatch_inner(engine, &req.method, &req.params) {
        Ok(result) => JsonRpcResponse::ok(id, result),
        Err(err) => JsonRpcResponse::err(id, err),
    }
}

fn dispatch_inner(
    engine: &EngineHandle,
    method: &str,
    raw_params: &[Value],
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
            return handle_multicall(engine, raw_params);
        }
        _ => {}
    }

    let secret = engine.get_config().rpc_secret;
    let params = verify_and_strip_token(&secret, raw_params)?;

    match method {
        "aria2.addUri" => handle_add_uri(engine, params),
        "aria2.tellStatus" => handle_tell_status(engine, params),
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
            engine
                .pause(&gid)
                .map_err(|e| JsonRpcError::internal(e.to_string()))?;
            Ok(json!(gid.as_str()))
        }
        "aria2.pauseAll" | "aria2.forcePauseAll" => {
            engine
                .pause_all()
                .map_err(|e| JsonRpcError::internal(e.to_string()))?;
            Ok(json!("OK"))
        }
        "aria2.unpause" => {
            let gid = req_gid(params)?;
            engine
                .unpause(&gid)
                .map_err(|e| JsonRpcError::internal(e.to_string()))?;
            Ok(json!(gid.as_str()))
        }
        "aria2.unpauseAll" => {
            engine
                .unpause_all()
                .map_err(|e| JsonRpcError::internal(e.to_string()))?;
            Ok(json!("OK"))
        }
        "aria2.remove" | "aria2.forceRemove" | "aria2.removeDownloadResult" => {
            let gid = req_gid(params)?;
            engine
                .remove(&gid, false)
                .map_err(|e| JsonRpcError::internal(e.to_string()))?;
            Ok(json!(gid.as_str()))
        }
        "aria2.purgeDownloadResult" => {
            engine
                .purge_stopped()
                .map_err(|e| JsonRpcError::internal(e.to_string()))?;
            Ok(json!("OK"))
        }
        "aria2.getGlobalStat" => Ok(stats_to_aria2(&engine.global_stats())),
        "aria2.getGlobalOption" => Ok(config_to_aria2_options(&engine.get_config())),
        "aria2.changeGlobalOption" => {
            let Some(Value::Object(map)) = params.first() else {
                return Err(JsonRpcError::invalid_params("expected options object"));
            };
            let mut cfg = engine.get_config();
            apply_aria2_global_options(&mut cfg, map);
            engine
                .update_config(cfg)
                .map_err(|e| JsonRpcError::internal(e.to_string()))?;
            Ok(json!("OK"))
        }
        "aria2.getVersion" => Ok(json!({
            "version": "1.37.0",
            "enabledFeatures": [
                "Async DNS",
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

fn handle_multicall(engine: &EngineHandle, raw_params: &[Value]) -> Result<Value, JsonRpcError> {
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
            .cloned()
            .unwrap_or_default();

        match dispatch_inner(engine, method, &sub_params) {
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

fn handle_add_uri(engine: &EngineHandle, params: &[Value]) -> Result<Value, JsonRpcError> {
    let Some(Value::Array(uris_val)) = params.first() else {
        return Err(JsonRpcError::invalid_params(
            "first argument must be an array of URIs",
        ));
    };

    let uris: Vec<String> = uris_val
        .iter()
        .filter_map(|v| v.as_str().map(|s| s.to_string()))
        .collect();
    if uris.is_empty() {
        return Err(JsonRpcError::invalid_params("URI array must not be empty"));
    }

    let options = match params.get(1) {
        Some(Value::Object(map)) => parse_aria2_task_options(map),
        _ => TaskOptions::default(),
    };

    let gid = engine
        .add_uri(uris, options)
        .map_err(|e| JsonRpcError::internal(e.to_string()))?;
    Ok(json!(gid.as_str()))
}

fn handle_tell_status(engine: &EngineHandle, params: &[Value]) -> Result<Value, JsonRpcError> {
    let gid = req_gid(params)?;
    let keys = parse_keys_param(params.get(1));
    let Some(task) = engine.get_task(&gid) else {
        return Err(JsonRpcError::internal(format!("GID {gid} is not found")));
    };
    Ok(task_to_aria2_status(&task, keys.as_deref()))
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
