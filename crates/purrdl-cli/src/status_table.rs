use console::style;
use purrdl_core::format::{format_bytes, format_speed};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

pub fn print_daemon_status(
    stats: &Value,
    active: &[Value],
    waiting: &[Value],
    stopped: &[Value],
    json_mode: bool,
) {
    if json_mode {
        println!(
            "{}",
            json!({
                "stats": stats,
                "active": active,
                "waiting": waiting,
                "stopped": stopped,
            })
        );
        return;
    }

    let down = number(&stats["downloadSpeed"]);
    let up = number(&stats["uploadSpeed"]);
    let num_active = stats["numActive"].as_str().unwrap_or("0");
    let num_waiting = stats["numWaiting"].as_str().unwrap_or("0");
    let num_stopped = stats["numStopped"].as_str().unwrap_or("0");

    if up > 0 {
        println!(
            "PurrDL 后台状态 | 活跃: {num_active}  等待/暂停: {num_waiting}  已完成: {num_stopped}  ↓ {}  ↑ {}",
            format_speed(down),
            format_speed(up)
        );
    } else {
        println!(
            "PurrDL 后台状态 | 活跃: {num_active}  等待/暂停: {num_waiting}  已完成: {num_stopped}  ↓ {}",
            format_speed(down)
        );
    }

    let all: Vec<&Value> = active
        .iter()
        .chain(waiting.iter())
        .chain(stopped.iter().take(10))
        .collect();
    if all.is_empty() {
        println!("  (暂无任务)");
        return;
    }

    println!(
        "{:<10} {:<8} {:<32} {:>6}  {:<19} {:>12}",
        "GID", "状态", "文件名", "进度", "大小", "速率"
    );
    println!("{}", "─".repeat(95));

    for item in all {
        let gid = item["gid"].as_str().unwrap_or("-");
        let short_gid = &gid[..gid.len().min(8)];
        let status = status_label(item);
        let filename = extract_aria2_filename(item);
        let total = number(&item["totalLength"]);
        let done = number(&item["completedLength"]);
        let speed = number(&item["downloadSpeed"]);
        let pct = percentage(done, total, item["status"] == "complete");
        let size_str = if total > 0 {
            format!("{}/{}", format_bytes(done), format_bytes(total))
        } else {
            format_bytes(done)
        };
        let speed_str = if speed > 0 {
            format!("↓ {}", format_speed(speed))
        } else {
            "-".to_string()
        };

        println!(
            "{:<10} {:<8} {:<32} {:>6}  {:<19} {:>12}",
            short_gid,
            status,
            truncate_label(&filename, 30),
            pct,
            size_str,
            speed_str
        );
    }
}

fn number(value: &Value) -> u64 {
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .unwrap_or(0)
}

fn enabled(value: &Value) -> bool {
    value == true || value == "true" || value == "1" || value == 1
}

fn status_label(item: &Value) -> &str {
    match item["status"].as_str().unwrap_or("-") {
        "active" => "下载中",
        "waiting" => "等待中",
        "paused" => "已暂停",
        "complete" => "已完成",
        "error" => "失败",
        "removed" => "已移除",
        other => other,
    }
}

fn percentage(done: u64, total: u64, complete: bool) -> String {
    if total > 0 {
        format!("{:.1}%", (done as f64 / total as f64 * 100.0).min(100.0))
    } else if complete {
        "100%".to_string()
    } else {
        "-".to_string()
    }
}

pub fn print_task_info(status: &Value, servers: &Value, peers: &Value, json_mode: bool) {
    if json_mode {
        println!(
            "{}",
            json!({ "status": status, "servers": servers, "peers": peers })
        );
    } else {
        println!("{}", format_task_info(status, servers, peers));
    }
}

fn format_task_info(status: &Value, servers: &Value, peers: &Value) -> String {
    let total = number(&status["totalLength"]);
    let done = number(&status["completedLength"]);
    let pct = percentage(done, total, status["status"] == "complete");
    let up = number(&status["uploadSpeed"]);
    let bt = !status["infoHash"].is_null() || !status["bittorrent"].is_null();
    let mut lines = vec![
        format!(
            "GID: {}  状态: {}",
            status["gid"].as_str().unwrap_or("-"),
            status_label(status)
        ),
        format!("文件名: {}", extract_aria2_filename(status)),
        format!("保存目录: {}", status["dir"].as_str().unwrap_or("-")),
        format!(
            "进度: {pct}  已完成 / 总大小: {} / {}",
            format_bytes(done),
            format_bytes(total)
        ),
        format!(
            "下载速率: {}  活跃连接数: {}",
            format_speed(number(&status["downloadSpeed"])),
            number(&status["connections"])
        ),
    ];
    if up > 0 || bt {
        lines.push(format!("上传速率: {}", format_speed(up)));
    }
    if bt {
        let peers = peers.as_array().map(Vec::as_slice).unwrap_or_default();
        let seeders = if status["numSeeders"].is_null() {
            peers.iter().filter(|p| enabled(&p["seeder"])).count() as u64
        } else {
            number(&status["numSeeders"])
        };
        let seeding = if enabled(&status["seeder"]) {
            "是"
        } else {
            "否"
        };
        lines.push(format!(
            "\nBitTorrent  InfoHash: {}",
            status["infoHash"].as_str().unwrap_or("-")
        ));
        lines.push(format!(
            "  做种状态: {seeding}  Seeders: {seeders}  已上传: {}",
            format_bytes(number(&status["uploadLength"]))
        ));
        if !peers.is_empty() {
            lines.push(format!("  已连接节点: {}", peers.len()));
        }
    }
    if !status["checkIntegrity"].is_null() {
        lines.push(format!(
            "完整性校验: {}",
            if enabled(&status["checkIntegrity"]) {
                "已开启"
            } else {
                "已关闭"
            }
        ));
    }
    if let Some(checksum) = status["checksum"].as_str() {
        lines.push(format!("校验值: {checksum}"));
    }
    if let Some(message) = status["errorMessage"].as_str().filter(|m| !m.is_empty()) {
        lines.push(
            style(format!("错误详情: {message}"))
                .red()
                .bold()
                .to_string(),
        );
    }

    let files = status["files"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if !files.is_empty() {
        lines.push(format!("\n文件清单 ({})", files.len()));
        for (i, file) in files.iter().enumerate() {
            let index = if file["index"].is_null() {
                i as u64 + 1
            } else {
                number(&file["index"])
            };
            let mark = if enabled(&file["selected"]) {
                "[✓]"
            } else {
                "[ ]"
            };
            lines.push(format!(
                "  {index} {mark}  {} / {}  {}",
                format_bytes(number(&file["completedLength"])),
                format_bytes(number(&file["length"])),
                file["path"].as_str().unwrap_or("-")
            ));
        }
    }
    append_sources(&mut lines, files, servers);
    lines.join("\n")
}

fn append_sources(lines: &mut Vec<String>, files: &[Value], servers: &Value) {
    // getServers lists active connections only. Keep inactive mirrors from tellStatus.
    let mut sources = BTreeMap::new();
    for file in files {
        for source in file["uris"].as_array().into_iter().flatten() {
            if let Some(uri) = source["uri"].as_str() {
                sources.insert(uri, source);
            }
        }
    }
    for group in servers.as_array().into_iter().flatten() {
        let entries = group["servers"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_else(|| std::slice::from_ref(group));
        for source in entries {
            if let Some(uri) = source["uri"]
                .as_str()
                .or_else(|| source["currentUri"].as_str())
            {
                sources.insert(uri, source);
            }
        }
    }
    if sources.is_empty() {
        return;
    }
    lines.push("\n下载源 / 镜像".into());
    for (uri, source) in sources {
        let state = source["status"].as_str().unwrap_or("used");
        let mut line = format!("  [{state}] {uri}");
        if let Some(current) = source["currentUri"].as_str().filter(|s| *s != uri) {
            line.push_str(&format!(" → {current}"));
        }
        if !source["downloadSpeed"].is_null() {
            line.push_str(&format!(
                "  ↓ {}",
                format_speed(number(&source["downloadSpeed"]))
            ));
        }
        lines.push(line);
    }
}

fn extract_aria2_filename(item: &Value) -> String {
    if let Some(name) = item["bittorrent"]["info"]["name"].as_str()
        && !name.is_empty()
    {
        return name.to_string();
    }
    if let Some(path) = item["files"][0]["path"].as_str()
        && !path.is_empty()
    {
        return Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(path)
            .to_string();
    }
    item["gid"].as_str().unwrap_or("unknown").to_string()
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let prefix: String = s.chars().take(keep).collect();
    format!("{prefix}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_info_includes_progress_integrity_and_active_and_idle_mirrors() {
        let status = json!({
            "gid": "1234567890abcdef", "status": "active", "dir": "/downloads",
            "totalLength": "2048", "completedLength": "512", "downloadSpeed": "1024", "connections": "2",
            "checkIntegrity": true, "checksum": "md5=900150983cd24fb0d6963f7d28e17f72",
            "files": [{"index":"1", "path":"/downloads/a.bin", "selected":"true", "length":"2048", "completedLength":"512",
                "uris": [{"uri":"https://a", "status":"used"}, {"uri":"https://b", "status":"waiting"}]}]
        });
        let servers = json!([{"index":"1", "servers":[{"uri":"https://a", "currentUri":"https://cdn", "downloadSpeed":"512"}]}]);
        let text = format_task_info(&status, &servers, &json!([]));
        for part in [
            "GID: 1234567890abcdef",
            "状态: 下载中",
            "文件名: a.bin",
            "保存目录: /downloads",
            "25.0%",
            "512 B / 2.0 KB",
            "下载速率: 1.0 KB/s",
            "活跃连接数: 2",
            "完整性校验: 已开启",
            "md5=90015098",
            "1 [✓]",
            "https://a → https://cdn  ↓ 512 B/s",
            "[waiting] https://b",
        ] {
            assert!(text.contains(part), "missing {part}: {text}");
        }
        assert!(!text.contains("上传速率"));
        assert_eq!(text.matches("https://a").count(), 1);
    }

    #[test]
    fn bt_info_shows_selection_uploads_and_seeder_fallback() {
        let status = json!({
            "status": "complete", "infoHash": "aabbcc", "seeder": "true", "numSeeders": "7", "uploadLength": 4096,
            "bittorrent": {"info":{"name":"Bundle"}},
            "files": [
                {"index":"1", "selected":true, "path":"a", "completedLength":"16", "length":"16"},
                {"index":"2", "selected":"false", "path":"b", "completedLength":0, "length":63}
            ]
        });
        let text = format_task_info(&status, &json!([]), &json!([]));
        for part in [
            "文件名: Bundle",
            "100%",
            "InfoHash: aabbcc",
            "做种状态: 是",
            "Seeders: 7",
            "已上传: 4.0 KB",
            "上传速率: 0 B/s",
            "1 [✓]  16 B / 16 B  a",
            "2 [ ]  0 B / 63 B  b",
        ] {
            assert!(text.contains(part), "missing {part}: {text}");
        }
    }

    #[test]
    fn failed_task_displays_the_error_and_uri_without_servers() {
        let status = json!({"status":"error", "errorMessage":"HTTP 403 Forbidden", "files":[{"uris":[{"uri":"http://mirror", "status":"used"}]}]});
        let text = format_task_info(&status, &Value::Null, &Value::Null);
        assert!(text.contains("状态: 失败"));
        assert!(text.contains("错误详情: HTTP 403 Forbidden"));
        assert!(text.contains("[used] http://mirror"));
        assert!(!text.contains("NaN"));
    }
}
