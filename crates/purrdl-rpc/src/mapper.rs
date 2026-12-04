use purrdl_core::{
    AppConfig, FileConflictPolicy, GlobalStats, TaskOptions, TaskSnapshot, TaskStatus,
};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

/// Converts a `TaskSnapshot` into an Aria2-compatible JSON status object.
pub fn task_to_aria2_status(task: &TaskSnapshot, keys: Option<&[String]>) -> Value {
    let total_length = task.total_length.unwrap_or(0);
    let uris: Vec<Value> = task
        .urls
        .iter()
        .map(|u| {
            json!({
                "status": "used",
                "uri": u,
            })
        })
        .collect();

    let file_obj = json!({
        "index": "1",
        "path": task.target_path.to_string_lossy(),
        "length": total_length.to_string(),
        "completedLength": task.completed_length.to_string(),
        "selected": "true",
        "uris": uris,
    });

    let upload_length = task.bt.as_ref().map(|b| b.uploaded_bytes).unwrap_or(0);
    let upload_speed = task.bt.as_ref().map(|b| b.upload_speed).unwrap_or(0);

    let mut obj = Map::new();
    obj.insert("gid".into(), json!(task.id.as_str()));
    obj.insert("status".into(), json!(task.status.aria2_name()));
    obj.insert("totalLength".into(), json!(total_length.to_string()));
    obj.insert(
        "completedLength".into(),
        json!(task.completed_length.to_string()),
    );
    obj.insert("uploadLength".into(), json!(upload_length.to_string()));
    obj.insert(
        "downloadSpeed".into(),
        json!(task.download_speed.to_string()),
    );
    obj.insert("uploadSpeed".into(), json!(upload_speed.to_string()));
    obj.insert("connections".into(), json!(task.connections.to_string()));
    obj.insert("dir".into(), json!(task.dir.to_string_lossy()));
    obj.insert("files".into(), Value::Array(vec![file_obj]));
    obj.insert(
        "numPieces".into(),
        json!(task.segments.len().max(1).to_string()),
    );
    obj.insert("pieceLength".into(), json!("1048576"));

    if let Some(ref bt) = task.bt {
        if !bt.info_hash.is_empty() {
            obj.insert("infoHash".into(), json!(bt.info_hash));
        }
        obj.insert("numSeeders".into(), json!(bt.seeders.to_string()));
        obj.insert(
            "seeder".into(),
            json!(if bt.seeding { "true" } else { "false" }),
        );
        obj.insert(
            "bittorrent".into(),
            json!({
                "info": {
                    "name": task.filename,
                }
            }),
        );
    }

    if task.status == TaskStatus::Error {
        obj.insert("errorCode".into(), json!("1"));
        if let Some(ref msg) = task.error_message {
            obj.insert("errorMessage".into(), json!(msg));
        }
    }

    if let Some(filter_keys) = keys
        && !filter_keys.is_empty()
    {
        obj.retain(|k, _| filter_keys.iter().any(|wanted| wanted == k));
    }

    Value::Object(obj)
}

pub fn stats_to_aria2(stats: &GlobalStats) -> Value {
    json!({
        "downloadSpeed": stats.download_speed.to_string(),
        "uploadSpeed": stats.upload_speed.to_string(),
        "numActive": stats.num_active.to_string(),
        "numWaiting": stats.num_waiting.to_string(),
        "numStopped": stats.num_stopped.to_string(),
        "numStoppedTotal": stats.num_stopped_total.to_string(),
    })
}

pub fn config_to_aria2_options(cfg: &AppConfig) -> Value {
    json!({
        "dir": cfg.download_dir.to_string_lossy(),
        "max-concurrent-downloads": cfg.max_concurrent_downloads.to_string(),
        "split": cfg.default_splits.to_string(),
        "max-connection-per-server": cfg.default_splits.to_string(),
        "max-overall-download-limit": cfg.max_overall_download_limit.to_string(),
        "max-download-limit": cfg.max_task_download_limit.to_string(),
        "max-overall-upload-limit": cfg.bt_max_upload_limit.to_string(),
        "enable-dht": if cfg.bt_enable_dht { "true" } else { "false" },
        "listen-port": cfg.bt_listen_port.to_string(),
        "user-agent": cfg.user_agent,
        "all-proxy": cfg.proxy.clone().unwrap_or_default(),
    })
}

/// Parses Aria2 option maps passed to `aria2.addUri`.
pub fn parse_aria2_task_options(map: &Map<String, Value>) -> TaskOptions {
    let mut opts = TaskOptions::default();

    if let Some(dir) = str_opt(map, "dir") {
        opts.dir = Some(PathBuf::from(dir));
    }
    if let Some(out) = str_opt(map, "out") {
        opts.out = Some(out);
    }
    if let Some(split) = str_opt(map, "split")
        .or_else(|| str_opt(map, "max-connection-per-server"))
        .and_then(|s| s.parse::<usize>().ok())
    {
        opts.splits = Some(split.clamp(1, 32));
    }
    if let Some(referer) = str_opt(map, "referer") {
        opts.referer = Some(referer);
    }
    if let Some(ua) = str_opt(map, "user-agent") {
        opts.user_agent = Some(ua);
    }
    if let Some(proxy) = str_opt(map, "all-proxy")
        .or_else(|| str_opt(map, "https-proxy"))
        .or_else(|| str_opt(map, "http-proxy"))
    {
        opts.proxy = Some(proxy);
    }
    if let Some(limit) = str_opt(map, "max-download-limit").and_then(|s| parse_aria2_size(&s)) {
        opts.max_download_limit = Some(limit);
    }
    if let Some(pause_val) = map.get("pause") {
        opts.pause_on_add = parse_aria2_bool(pause_val).unwrap_or(false);
    }

    let allow_overwrite = map.get("allow-overwrite").and_then(parse_aria2_bool);
    let auto_renaming = map.get("auto-file-renaming").and_then(parse_aria2_bool);
    opts.conflict_policy = match (allow_overwrite, auto_renaming) {
        (Some(true), _) => Some(FileConflictPolicy::Overwrite),
        (Some(false), Some(false)) | (None, Some(false)) => Some(FileConflictPolicy::Skip),
        (_, Some(true)) => Some(FileConflictPolicy::Rename),
        _ => None,
    };

    // `header` in Aria2 can be a single "Name: Value" string or an array of such strings.
    if let Some(header_val) = map.get("header") {
        match header_val {
            Value::String(line) => insert_header_line(&mut opts, line),
            Value::Array(lines) => {
                for item in lines {
                    if let Some(line) = item.as_str() {
                        insert_header_line(&mut opts, line);
                    }
                }
            }
            _ => {}
        }
    }

    opts
}

pub fn apply_aria2_global_options(cfg: &mut AppConfig, map: &Map<String, Value>) {
    if let Some(dir) = str_opt(map, "dir") {
        cfg.download_dir = PathBuf::from(dir);
    }
    if let Some(max_conc) =
        str_opt(map, "max-concurrent-downloads").and_then(|s| s.parse::<usize>().ok())
    {
        cfg.max_concurrent_downloads = max_conc;
    }
    if let Some(split) = str_opt(map, "split")
        .or_else(|| str_opt(map, "max-connection-per-server"))
        .and_then(|s| s.parse::<usize>().ok())
    {
        cfg.default_splits = split;
    }
    if let Some(limit) =
        str_opt(map, "max-overall-download-limit").and_then(|s| parse_aria2_size(&s))
    {
        cfg.max_overall_download_limit = limit;
    }
    if let Some(limit) = str_opt(map, "max-download-limit").and_then(|s| parse_aria2_size(&s)) {
        cfg.max_task_download_limit = limit;
    }
    if let Some(limit) = str_opt(map, "max-overall-upload-limit").and_then(|s| parse_aria2_size(&s))
    {
        cfg.bt_max_upload_limit = limit;
    }
    if let Some(dht_val) = map.get("enable-dht") {
        cfg.bt_enable_dht = match dht_val {
            Value::Bool(b) => *b,
            Value::String(s) => s.eq_ignore_ascii_case("true"),
            _ => cfg.bt_enable_dht,
        };
    }
    if let Some(port) = str_opt(map, "listen-port").and_then(|s| s.parse::<u16>().ok()) {
        cfg.bt_listen_port = port;
    }
    if let Some(ua) = str_opt(map, "user-agent") {
        cfg.user_agent = ua;
    }
    if let Some(proxy) = map.get("all-proxy").and_then(|v| v.as_str()) {
        cfg.proxy = if proxy.trim().is_empty() {
            None
        } else {
            Some(proxy.trim().to_string())
        };
    }
}

/// Parses Aria2 numeric strings with optional `K` / `M` / `G` suffix (e.g. `"512K"`, `"2M"`).
pub fn parse_aria2_size(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let last = trimmed.chars().last()?;
    let (num_part, mult) = match last.to_ascii_uppercase() {
        'K' => (&trimmed[..trimmed.len() - 1], 1024u64),
        'M' => (&trimmed[..trimmed.len() - 1], 1024u64 * 1024),
        'G' => (&trimmed[..trimmed.len() - 1], 1024u64 * 1024 * 1024),
        _ => (trimmed, 1u64),
    };
    num_part
        .trim()
        .parse::<u64>()
        .ok()
        .map(|n| n.saturating_mul(mult))
}

fn str_opt(map: &Map<String, Value>, key: &str) -> Option<String> {
    match map.get(key) {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn parse_aria2_bool(val: &Value) -> Option<bool> {
    match val {
        Value::Bool(b) => Some(*b),
        Value::String(s) if s.eq_ignore_ascii_case("true") => Some(true),
        Value::String(s) if s.eq_ignore_ascii_case("false") => Some(false),
        _ => None,
    }
}

fn insert_header_line(opts: &mut TaskOptions, line: &str) {
    if let Some((k, v)) = line.split_once(':') {
        let key = k.trim();
        let val = v.trim();
        if !key.is_empty() {
            opts.headers.insert(key.to_string(), val.to_string());
        }
    }
}
