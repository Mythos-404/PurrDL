use purrdl_core::format::{format_bytes, format_speed};
use serde_json::{Value, json};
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

    let down: u64 = stats["downloadSpeed"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let up: u64 = stats["uploadSpeed"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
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
        let status = match item["status"].as_str().unwrap_or("") {
            "active" => "下载中",
            "waiting" => "等待中",
            "paused" => "已暂停",
            "complete" => "已完成",
            "error" => "失败",
            other => other,
        };
        let filename = extract_aria2_filename(item);
        let total: u64 = item["totalLength"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let done: u64 = item["completedLength"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let speed: u64 = item["downloadSpeed"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let pct = if total > 0 {
            format!("{:.1}%", (done as f64 / total as f64 * 100.0).min(100.0))
        } else if status == "已完成" {
            "100%".to_string()
        } else {
            "-".to_string()
        };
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
