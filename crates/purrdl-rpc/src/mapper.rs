use crate::protocol::JsonRpcError;
use purrdl_core::{
    AppConfig, ChecksumSpec, FileConflictPolicy, GlobalStats, TaskKind, TaskOptionPatch,
    TaskOptions, TaskSnapshot, TaskStatus,
};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

pub fn task_to_aria2_uris(task: &TaskSnapshot) -> Value {
    if task.mirrors.is_empty() {
        return Value::Array(
            task.urls
                .iter()
                .map(|url| json!({"uri": url, "status": "used"}))
                .collect(),
        );
    }
    Value::Array(
        task.mirrors
            .iter()
            .map(|mirror| {
                let used = mirror.active_workers > 0 || mirror.total_bytes > 0;
                json!({"uri": mirror.url, "status": if used { "used" } else { "waiting" }})
            })
            .collect(),
    )
}

pub fn task_to_aria2_servers(task: &TaskSnapshot) -> Value {
    if task.kind == TaskKind::BitTorrent {
        return json!([]);
    }
    let servers: Vec<_> = task
        .mirrors
        .iter()
        .map(|mirror| {
            json!({
                "uri": mirror.url,
                "currentUri": mirror.url,
                "downloadSpeed": mirror.ewma_bps.to_string(),
            })
        })
        .collect();
    json!([{ "index": "1", "servers": servers }])
}

pub fn task_to_aria2_files(task: &TaskSnapshot) -> Value {
    if task.files.is_empty() {
        return json!([{
            "index": "1",
            "path": task.target_path.to_string_lossy(),
            "length": task.total_length.unwrap_or(0).to_string(),
            "completedLength": task.completed_length.to_string(),
            "selected": "true",
            "uris": task_to_aria2_uris(task),
        }]);
    }
    // Torrent entries already use one-based indices. The magnet isn't a per-file URI.
    Value::Array(
        task.files
            .iter()
            .map(|file| {
                json!({
                    "index": file.index.to_string(),
                    "path": task.dir.join(&file.path).to_string_lossy(),
                    "length": file.length.to_string(),
                    "completedLength": file.completed_length.to_string(),
                    "selected": file.selected.to_string(),
                    "uris": [],
                })
            })
            .collect(),
    )
}

/// Converts a `TaskSnapshot` into an Aria2-compatible JSON status object.
pub fn task_to_aria2_status(task: &TaskSnapshot, keys: Option<&[String]>) -> Value {
    let total_length = task.total_length.unwrap_or(0);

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
    if keys.is_none_or(|keys| keys.is_empty() || keys.iter().any(|k| k == "files")) {
        obj.insert("files".into(), task_to_aria2_files(task));
    }
    if task.verifying {
        obj.insert("verifyIntegrityPending".into(), json!("true"));
    }
    if task.checksum_verified == Some(true) {
        obj.insert("verifiedLength".into(), json!(total_length.to_string()));
    }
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
        "all-proxy": cfg.proxy.as_deref().unwrap_or_default(),
        "bt-tracker": cfg.bt_trackers.join(","),
        "max-tries": cfg.max_retries.to_string(),
        "retry-wait": cfg.retry_wait_secs.to_string(),
    })
}

pub fn task_to_aria2_options(task: &TaskSnapshot, cfg: &AppConfig) -> Value {
    let opts = &task.options;
    let splits = opts.splits.unwrap_or(cfg.default_splits);
    let policy = opts.conflict_policy.unwrap_or(cfg.file_conflict_policy);
    let trackers = if opts.bt_trackers.is_empty() {
        &cfg.bt_trackers
    } else {
        &opts.bt_trackers
    };
    let mut result = json!({
        "dir": task.dir.to_string_lossy(),
        "out": opts.out.as_deref().unwrap_or(&task.filename),
        "split": splits.to_string(),
        "max-connection-per-server": splits.to_string(),
        "max-download-limit": opts.max_download_limit.unwrap_or(cfg.max_task_download_limit).to_string(),
        "referer": opts.referer.as_deref().unwrap_or_default(),
        "user-agent": opts.user_agent.as_deref().unwrap_or(&cfg.user_agent),
        "all-proxy": opts.proxy.as_deref().or(cfg.proxy.as_deref()).unwrap_or_default(),
        "no-proxy": opts.no_proxy.to_string(),
        "allow-overwrite": (policy == FileConflictPolicy::Overwrite).to_string(),
        "auto-file-renaming": (policy == FileConflictPolicy::Rename).to_string(),
        "pause": opts.pause_on_add.to_string(),
        "max-tries": opts.max_retries.unwrap_or(cfg.max_retries).to_string(),
        "retry-wait": opts.retry_wait_secs.unwrap_or(cfg.retry_wait_secs).to_string(),
        "bt-tracker": trackers.join(","),
    });
    if let Some(spec) = &opts.checksum {
        result["checksum"] = json!(spec.to_aria2_string());
    }
    if let Some(indices) = &opts.selected_files {
        result["select-file"] = json!(
            indices
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(",")
        );
    }
    if !opts.headers.is_empty() {
        result["header"] = Value::Array(
            opts.headers
                .iter()
                .map(|(k, v)| json!(format!("{k}: {v}")))
                .collect(),
        );
    }
    result
}

/// Best-effort mapping for callers reading Aria2 option maps. RPC mutations use
/// `try_parse_aria2_task_options` so a malformed selection or digest cannot be lost.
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
    opts.no_proxy = map
        .get("no-proxy")
        .and_then(parse_aria2_bool)
        .unwrap_or(false);
    opts.checksum = map
        .get("checksum")
        .and_then(Value::as_str)
        .and_then(|s| ChecksumSpec::parse(s).ok());
    opts.selected_files = str_opt(map, "select-file").and_then(|s| parse_selection(&s));
    opts.bt_trackers = trackers_opt(map).unwrap_or_default();
    opts.max_retries = str_opt(map, "max-tries").and_then(|s| s.parse().ok());
    opts.retry_wait_secs = str_opt(map, "retry-wait").and_then(|s| s.parse().ok());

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

pub fn try_parse_aria2_task_options(map: &Map<String, Value>) -> Result<TaskOptions, JsonRpcError> {
    let opts = parse_aria2_task_options(map);
    for (key, parsed) in [
        ("checksum", opts.checksum.is_some()),
        ("select-file", opts.selected_files.is_some()),
        ("max-tries", opts.max_retries.is_some()),
        ("retry-wait", opts.retry_wait_secs.is_some()),
        ("max-download-limit", opts.max_download_limit.is_some()),
        ("split", opts.splits.is_some()),
        ("max-connection-per-server", opts.splits.is_some()),
    ] {
        if !parsed
            && let Some(value) = map.get(key)
            && !value.as_str().is_some_and(|s| s.trim().is_empty())
        {
            return Err(JsonRpcError::invalid_params(format!(
                "invalid {key} option"
            )));
        }
    }
    Ok(opts)
}

/// An absent option leaves the existing value alone; an explicit empty value clears it.
pub fn parse_aria2_task_patch(map: &Map<String, Value>) -> Result<TaskOptionPatch, JsonRpcError> {
    let opts = try_parse_aria2_task_options(map)?;
    Ok(TaskOptionPatch {
        max_download_limit: opts.max_download_limit,
        splits: opts.splits,
        referer: map.contains_key("referer").then_some(opts.referer),
        user_agent: map.contains_key("user-agent").then_some(opts.user_agent),
        proxy: map.contains_key("all-proxy").then_some(opts.proxy),
        no_proxy: map.get("no-proxy").and_then(parse_aria2_bool),
        selected_files: map
            .contains_key("select-file")
            .then_some(opts.selected_files),
        checksum: map.contains_key("checksum").then_some(opts.checksum),
        max_retries: opts.max_retries,
        retry_wait_secs: opts.retry_wait_secs,
        headers: map.contains_key("header").then_some(opts.headers),
        ..Default::default()
    })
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
    if let Some(trackers) = trackers_opt(map) {
        cfg.bt_trackers = trackers;
    }
    if let Some(retries) = str_opt(map, "max-tries").and_then(|s| s.parse().ok()) {
        cfg.max_retries = retries;
    }
    if let Some(wait) = str_opt(map, "retry-wait").and_then(|s| s.parse().ok()) {
        cfg.retry_wait_secs = wait;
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

fn trackers_opt(map: &Map<String, Value>) -> Option<Vec<String>> {
    let raw = map.get("bt-tracker")?.as_str()?;
    Some(
        raw.split(',')
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(String::from)
            .collect(),
    )
}

fn parse_selection(raw: &str) -> Option<Vec<usize>> {
    // Bound expansion before allocating: a short RPC string can describe billions of files.
    const MAX_SELECTED: usize = 1_000_000;
    let index = |s: &str| {
        let s = s.trim();
        s.parse::<usize>()
            .ok()
            .filter(|&n| n > 0 && s.bytes().all(|b| b.is_ascii_digit()))
    };
    let mut files = Vec::new();
    for token in raw.split(',') {
        let (first, last) = token.split_once('-').unwrap_or((token, token));
        let (first, last) = (index(first)?, index(last)?);
        if first > last || last - first >= MAX_SELECTED - files.len() {
            return None;
        }
        files.extend(first..=last);
    }
    files.sort_unstable();
    files.dedup();
    Some(files)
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
