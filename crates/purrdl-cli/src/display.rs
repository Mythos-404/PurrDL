use console::style;
use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle};
use purrdl_core::format::{format_bytes, format_eta, format_speed};
use purrdl_core::{HeuristicPhase, TaskId, TaskKind, TaskSnapshot, TaskStatus};
use serde_json::json;
use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::Path;
use std::time::{Duration, Instant};

struct TaskBarState {
    pb: ProgressBar,
    determinate: bool,
    started_at: Instant,
    filename: String,
}

pub struct DirectProgressUI {
    json_mode: bool,
    quiet: bool,
    interactive: bool,
    multi: MultiProgress,
    bars: HashMap<TaskId, TaskBarState>,
    started_fallback: HashMap<TaskId, Instant>,
}

impl DirectProgressUI {
    pub fn new(json_mode: bool, quiet: bool) -> Self {
        let interactive = !json_mode && !quiet && std::io::stderr().is_terminal();
        let multi = if interactive {
            MultiProgress::new()
        } else {
            MultiProgress::with_draw_target(ProgressDrawTarget::hidden())
        };
        Self {
            json_mode,
            quiet,
            interactive,
            multi,
            bars: HashMap::new(),
            started_fallback: HashMap::new(),
        }
    }

    pub fn log_resume(&self, filename: &str) {
        if self.quiet || self.json_mode {
            return;
        }
        if self.interactive {
            let line = format!(
                "{} {}  {}",
                style(" CONT ").black().on_cyan().bold(),
                style(filename).bold(),
                style("检测到未完成断点，继续下载").dim(),
            );
            let _ = self.multi.println(line);
        } else {
            eprintln!("[CONT] {filename}  检测到未完成断点，继续下载");
        }
    }

    pub fn log_retry(
        &mut self,
        id: &TaskId,
        filename: &str,
        attempt: u64,
        max_retries: u64,
        wait_secs: u64,
        message: &str,
    ) {
        if let Some(state) = self.bars.remove(id) {
            state.pb.finish_and_clear();
        }
        self.started_fallback.remove(id);

        if self.json_mode {
            println!(
                "{}",
                json!({
                    "event": "retry",
                    "id": id.as_str(),
                    "filename": filename,
                    "attempt": attempt,
                    "max_retries": max_retries,
                    "wait_secs": wait_secs,
                    "error": message,
                })
            );
            return;
        }

        if self.quiet {
            return;
        }
        if self.interactive {
            let line = format!(
                "{} {}  {}",
                style(" RTRY ").black().on_yellow().bold(),
                style(filename).bold(),
                style(format!(
                    "{wait_secs}s 后重试 ({attempt}/{max_retries}): {message}"
                ))
                .dim(),
            );
            let _ = self.multi.println(line);
        } else {
            eprintln!(
                "[RTRY] {filename}  {wait_secs}s 后重试 ({attempt}/{max_retries}): {message}"
            );
        }
    }

    pub fn register_task(&mut self, id: &TaskId, initial_name: &str) {
        let now = Instant::now();
        self.started_fallback.entry(id.clone()).or_insert(now);
        if !self.interactive || self.bars.contains_key(id) {
            return;
        }
        let pb = self.multi.add(ProgressBar::new_spinner());
        pb.set_style(spinner_style());
        pb.enable_steady_tick(Duration::from_millis(120));
        pb.set_prefix(marquee_label(initial_name, 28, Duration::ZERO));
        pb.set_message("连接中...");
        self.bars.insert(
            id.clone(),
            TaskBarState {
                pb,
                determinate: false,
                started_at: now,
                filename: initial_name.to_string(),
            },
        );
    }

    pub fn update_task(&mut self, task: &TaskSnapshot) {
        if !self.interactive {
            return;
        }

        let determinate = task.total_length.is_some_and(|t| t > 0);
        let fallback_start = self
            .started_fallback
            .get(&task.id)
            .copied()
            .unwrap_or_else(Instant::now);

        let state = self.bars.entry(task.id.clone()).or_insert_with(|| {
            let pb = if let Some(total) = task.total_length.filter(|&t| t > 0) {
                let pb = self.multi.add(ProgressBar::new(total));
                pb.set_style(determinate_style());
                pb
            } else {
                let pb = self.multi.add(ProgressBar::new_spinner());
                pb.set_style(spinner_style());
                pb.enable_steady_tick(Duration::from_millis(120));
                pb
            };
            TaskBarState {
                pb,
                determinate,
                started_at: fallback_start,
                filename: task.filename.clone(),
            }
        });

        if determinate && !state.determinate {
            state.pb.disable_steady_tick();
            state.pb.set_style(determinate_style());
            state.determinate = true;
        }
        if let Some(total) = task.total_length.filter(|&t| t > 0) {
            state.pb.set_length(total);
        }

        state.filename = task.filename.clone();
        state.pb.set_position(task.completed_length);
        let label = marquee_label(&task.filename, 28, state.started_at.elapsed());
        state.pb.set_prefix(label);
        state.pb.set_message(format_live_detail(task));
    }

    pub fn finish_completed(
        &mut self,
        id: &TaskId,
        filename: &str,
        path: &Path,
        total_length: u64,
    ) {
        let elapsed = self.take_elapsed(id);
        let avg_bps = compute_avg_bps(total_length, elapsed);

        if self.json_mode {
            println!(
                "{}",
                json!({
                    "event": "completed",
                    "id": id.as_str(),
                    "filename": filename,
                    "path": path.to_string_lossy(),
                    "bytes": total_length,
                    "avg_speed_bps": avg_bps,
                    "elapsed_ms": elapsed.as_millis() as u64,
                })
            );
            return;
        }

        let size_str = format_bytes(total_length);
        let elapsed_str = format_duration_short(elapsed);
        if let Some(state) = self.bars.remove(id) {
            let line = if avg_bps > 0 {
                format!(
                    "{} {}  {}  {}  {}",
                    style(" DONE ").black().on_green().bold(),
                    style(filename).bold(),
                    style(&size_str).dim(),
                    style(format!("↓ {}", format_speed(avg_bps))).cyan(),
                    style(&elapsed_str).dim(),
                )
            } else {
                format!(
                    "{} {}  {}  {}",
                    style(" DONE ").black().on_green().bold(),
                    style(filename).bold(),
                    style(&size_str).dim(),
                    style(&elapsed_str).dim(),
                )
            };
            finish_bar_in_place(state.pb, line);
        } else if !self.quiet {
            if avg_bps > 0 {
                println!(
                    "[DONE] {filename}  {size_str}  ↓ {}  {elapsed_str}",
                    format_speed(avg_bps)
                );
            } else {
                println!("[DONE] {filename}  {size_str}  {elapsed_str}");
            }
        }
    }

    pub fn finish_skipped(&mut self, id: &TaskId, filename: &str, path: &Path, existing_size: u64) {
        let _ = self.take_elapsed(id);

        if self.json_mode {
            println!(
                "{}",
                json!({
                    "event": "skipped",
                    "id": id.as_str(),
                    "filename": filename,
                    "path": path.to_string_lossy(),
                    "bytes": existing_size,
                })
            );
            return;
        }

        let size_str = format_bytes(existing_size);
        if let Some(state) = self.bars.remove(id) {
            let line = format!(
                "{} {}  {}",
                style(" SKIP ").black().on_yellow().bold(),
                style(filename).bold(),
                style(format!("已存在 ({size_str})")).dim(),
            );
            finish_bar_in_place(state.pb, line);
        } else if !self.quiet {
            println!("[SKIP] {filename}  已存在，跳过 ({size_str})");
        }
    }

    pub fn finish_error(&mut self, id: &TaskId, filename: &str, message: &str) {
        let _ = self.take_elapsed(id);

        if self.json_mode {
            println!(
                "{}",
                json!({
                    "event": "error",
                    "id": id.as_str(),
                    "filename": filename,
                    "error": message,
                })
            );
            return;
        }

        if let Some(state) = self.bars.remove(id) {
            let line = format!(
                "{} {}  {}",
                style(" FAIL ").white().on_red().bold(),
                style(filename).bold(),
                style(format!("失败: {message}")).red(),
            );
            finish_bar_in_place(state.pb, line);
        } else {
            eprintln!("[FAIL] {filename}  失败: {message}");
        }
    }

    pub fn finish_interrupted(&mut self) {
        for (_, state) in self.bars.drain() {
            state.pb.disable_steady_tick();
            state.pb.set_style(plain_line_style());
            state.pb.abandon_with_message(format!(
                "{} {}  {}",
                style(" STOP ").black().on_cyan().bold(),
                style(&state.filename).bold(),
                style("已暂停，断点已保存").dim(),
            ));
        }
        self.started_fallback.clear();
        if self.json_mode {
            println!("{}", json!({ "event": "interrupted" }));
        } else if !self.quiet && !self.interactive {
            eprintln!("[STOP] 已暂停并保存断点，重新运行相同命令可继续下载。");
        }
    }

    pub fn emit_json_summary(
        &self,
        completed: usize,
        skipped: usize,
        failed: usize,
        elapsed: Duration,
    ) {
        if self.json_mode {
            println!(
                "{}",
                json!({
                    "event": "summary",
                    "completed": completed,
                    "skipped": skipped,
                    "failed": failed,
                    "elapsed_ms": elapsed.as_millis() as u64,
                })
            );
        }
    }

    fn take_elapsed(&mut self, id: &TaskId) -> Duration {
        let started = self
            .bars
            .get(id)
            .map(|s| s.started_at)
            .or_else(|| self.started_fallback.remove(id))
            .unwrap_or_else(Instant::now);
        self.started_fallback.remove(id);
        started.elapsed()
    }
}

fn finish_bar_in_place(pb: ProgressBar, line: String) {
    pb.disable_steady_tick();
    pb.set_style(plain_line_style());
    pb.finish_with_message(line);
}

fn plain_line_style() -> ProgressStyle {
    ProgressStyle::with_template("{msg}").expect("valid plain template")
}

fn determinate_style() -> ProgressStyle {
    ProgressStyle::with_template(
        "{prefix:.cyan.bold} [{bar:24.cyan/blue}] {percent:>3}% {bytes}/{total_bytes} {msg}",
    )
    .expect("valid progress template")
    .progress_chars("━╸─")
}

fn spinner_style() -> ProgressStyle {
    ProgressStyle::with_template("{spinner:.cyan} {prefix:.cyan.bold} {bytes} {msg}")
        .expect("valid spinner template")
}

fn compute_avg_bps(bytes: u64, elapsed: Duration) -> u64 {
    let secs = elapsed.as_secs_f64();
    if bytes == 0 || secs < 0.005 {
        0
    } else {
        (bytes as f64 / secs) as u64
    }
}

fn format_duration_short(elapsed: Duration) -> String {
    let secs = elapsed.as_secs_f64();
    if secs < 1.0 {
        format!("{}ms", elapsed.as_millis())
    } else if secs < 60.0 {
        format!("{secs:.1}s")
    } else {
        let total = elapsed.as_secs();
        let m = total / 60;
        let s = total % 60;
        format!("{m}m{s:02}s")
    }
}

fn format_live_detail(task: &TaskSnapshot) -> String {
    if task.verifying {
        return "校验哈希中...".into();
    }
    match task.status {
        TaskStatus::Waiting => "等待调度...".to_string(),
        TaskStatus::Paused => "已暂停".to_string(),
        TaskStatus::Active => {
            if task.kind == TaskKind::BitTorrent {
                let (peers, seeders, up, seeding) = task
                    .bt
                    .as_ref()
                    .map(|b| (b.peers_live, b.seeders, b.upload_speed, b.seeding))
                    .unwrap_or((0, 0, 0, false));
                if seeding {
                    format!("做种中 · ↑ {} · Peers {}", format_speed(up), peers)
                } else if up > 0 {
                    format!(
                        "↓ {} · ↑ {} · {} · Peers {}/{}",
                        format_speed(task.download_speed),
                        format_speed(up),
                        format_eta(task.eta_secs),
                        peers,
                        seeders
                    )
                } else {
                    format!(
                        "↓ {} · {} · BT Peers {}/{}",
                        format_speed(task.download_speed),
                        format_eta(task.eta_secs),
                        peers,
                        seeders
                    )
                }
            } else {
                let mode = match task.heuristic {
                    Some(ref h) => match h.phase {
                        HeuristicPhase::Probing | HeuristicPhase::HostLearned => {
                            format!("启发式 {}/{}", h.current_workers, h.max_workers)
                        }
                        HeuristicPhase::Saturated => format!("饱和 {}T", h.current_workers),
                        HeuristicPhase::RateLimited => format!("429保护 {}T", h.current_workers),
                        HeuristicPhase::SpeedCapped => format!("限速 {}T", h.current_workers),
                        HeuristicPhase::SingleStream => "单流".to_string(),
                        HeuristicPhase::Fixed => format!("{}T", h.current_workers),
                    },
                    None if task.connections > 0 => format!("{}T", task.connections),
                    None => String::new(),
                };
                if mode.is_empty() {
                    format!(
                        "↓ {} · {}",
                        format_speed(task.download_speed),
                        format_eta(task.eta_secs)
                    )
                } else {
                    format!(
                        "↓ {} · {} · {}",
                        format_speed(task.download_speed),
                        format_eta(task.eta_secs),
                        mode
                    )
                }
            }
        }
        _ => String::new(),
    }
}

/// Renders a fixed-width scrolling marquee for filenames wider than `max_cols` terminal columns.
/// Preserves exact terminal column width (including CJK double-width chars) so the progress bar
/// never jitters horizontally.
fn marquee_label(text: &str, max_cols: usize, elapsed: Duration) -> String {
    if console::measure_text_width(text) <= max_cols {
        return text.to_string();
    }

    let mut ring: Vec<(char, usize)> = text
        .chars()
        .map(|ch| {
            let mut buf = [0u8; 4];
            let w = console::measure_text_width(ch.encode_utf8(&mut buf));
            (ch, w)
        })
        .collect();
    // Add 3-space visual gap between the end and start of the looping filename.
    ring.extend([(' ', 1), (' ', 1), (' ', 1)]);

    // Hold briefly (~1s) at the start so the user reads the beginning first, then scroll at ~4 chars/s.
    let hold_ms = 1000u128;
    let step_ms = 250u128;
    let elapsed_ms = elapsed.as_millis();
    let offset = if elapsed_ms < hold_ms {
        0
    } else {
        (((elapsed_ms - hold_ms) / step_ms) as usize) % ring.len()
    };

    let mut out = String::with_capacity(max_cols + 4);
    let mut cols = 0usize;
    for i in 0..ring.len() {
        let (ch, w) = ring[(offset + i) % ring.len()];
        if cols + w > max_cols {
            break;
        }
        out.push(ch);
        cols += w;
    }
    while cols < max_cols {
        out.push(' ');
        cols += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verification_replaces_transfer_details_in_the_progress_bar() {
        let mut task: TaskSnapshot = serde_json::from_value(json!({
            "id": "0123456789abcdef", "urls": [], "dir": ".", "filename": "test.bin",
            "target_path": "test.bin", "status": "active", "total_length": 42,
            "completed_length": 42, "download_speed": 0, "connections": 0,
            "progress": 1.0, "supports_range": true, "segments": [], "verifying": true,
            "created_at_ms": 0, "updated_at_ms": 0
        }))
        .unwrap();
        for kind in [TaskKind::Http, TaskKind::BitTorrent] {
            task.kind = kind;
            assert_eq!(format_live_detail(&task), "校验哈希中...");
        }
    }

    #[test]
    fn marquee_keeps_short_names_static_and_scrolls_long_names_with_fixed_width() {
        assert_eq!(
            marquee_label("short.bin", 28, Duration::from_secs(5)),
            "short.bin"
        );

        let long_ascii = "ubuntu-24.04.2-desktop-amd64-very-long-filename.iso";
        let t0 = marquee_label(long_ascii, 20, Duration::from_millis(200));
        let t1 = marquee_label(long_ascii, 20, Duration::from_millis(1500));
        assert_eq!(console::measure_text_width(&t0), 20);
        assert_eq!(console::measure_text_width(&t1), 20);
        assert_eq!(t0, "ubuntu-24.04.2-deskt");
        assert_ne!(t0, t1);

        let long_cjk = "测试超长中文文件名_PurrDL多线程高速下载示例压缩包.tar.gz";
        for ms in [0u64, 1000, 1250, 1500, 2750, 5000] {
            let frame = marquee_label(long_cjk, 20, Duration::from_millis(ms));
            assert_eq!(
                console::measure_text_width(&frame),
                20,
                "frame '{frame}' at {ms}ms must keep exact 20-col width"
            );
        }
    }
}
