use crate::cli::DownloadArgs;
use crate::input_file::{DownloadTarget, TargetSpec, parse_headers};
use crate::status_table::print_daemon_status;
use base64::Engine as _;
use console::style;
use purrdl_core::{FileConflictPolicy, RpcEndpointInfo};
use serde_json::{Map, Value, json};
use std::io::IsTerminal;
use std::process::ExitCode;
use std::time::Duration;

const DEFAULT_RPC_URL: &str = "http://127.0.0.1:6800/jsonrpc";

pub struct RpcClient {
    url: String,
    secret: String,
    http: reqwest::Client,
}

impl RpcClient {
    pub fn resolve(
        url_override: Option<&str>,
        secret_override: Option<&str>,
    ) -> Result<Self, String> {
        let discovered = RpcEndpointInfo::load_default();
        let env_url = std::env::var("PURRDL_RPC_URL").ok();
        let env_secret = std::env::var("PURRDL_RPC_SECRET").ok();

        let url = url_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                env_url
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| discovered.as_ref().map(|d| d.url.clone()))
            .unwrap_or_else(|| DEFAULT_RPC_URL.to_string());

        let secret = secret_override
            .map(str::to_string)
            .or(env_secret)
            .or_else(|| discovered.map(|d| d.secret))
            .unwrap_or_default();

        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| format!("初始化 HTTP 客户端失败: {e}"))?;

        Ok(Self { url, secret, http })
    }

    fn with_token(&self, mut params: Vec<Value>) -> Vec<Value> {
        if !self.secret.is_empty() {
            params.insert(0, json!(format!("token:{}", self.secret)));
        }
        params
    }

    async fn call(&self, method: &str, params: Vec<Value>) -> Result<Value, String> {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": "pdl",
            "method": method,
            "params": if method.starts_with("system.") { params } else { self.with_token(params) },
        });

        let payload_text =
            serde_json::to_string(&payload).map_err(|e| format!("序列化 RPC 请求失败: {e}"))?;

        let resp = self
            .http
            .post(&self.url)
            .header("content-type", "application/json")
            .body(payload_text)
            .send()
            .await
            .map_err(|e| {
                if e.is_connect() {
                    format!(
                        "无法连接到 PurrDL 后台 RPC ({})：请确认 purrdl.exe 已启动且开启了 Aria2 JSON-RPC",
                        self.url
                    )
                } else {
                    format!("RPC 请求失败 ({}): {e}", self.url)
                }
            })?;

        let body_text = resp
            .text()
            .await
            .map_err(|e| format!("读取 RPC 响应失败: {e}"))?;
        let body: Value =
            serde_json::from_str(&body_text).map_err(|e| format!("解析 RPC 响应失败: {e}"))?;

        if let Some(err) = body.get("error") {
            let msg = err["message"].as_str().unwrap_or("unknown RPC error");
            if msg.eq_ignore_ascii_case("Unauthorized") {
                return Err(
                    "RPC 鉴权失败（Unauthorized）：请通过 --rpc-secret 或 PURRDL_RPC_SECRET 提供正确密钥"
                        .into(),
                );
            }
            return Err(format!("RPC 返回错误: {msg}"));
        }

        Ok(body["result"].clone())
    }

    pub async fn push_targets(
        &self,
        targets: Vec<TargetSpec>,
        args: &DownloadArgs,
        json_mode: bool,
        quiet: bool,
    ) -> ExitCode {
        let base_headers = match parse_headers(&args.headers, args.cookie.as_deref()) {
            Ok(h) => h,
            Err(err) => {
                eprintln!("错误: {err}");
                return ExitCode::FAILURE;
            }
        };

        let multi = targets.len() > 1;
        let mut pushed = Vec::new();
        let mut failed = 0usize;

        for spec in targets {
            let mut opts = Map::new();
            if let Some(dir) = spec.dir.as_ref().or(args.dir.as_ref()) {
                opts.insert("dir".into(), json!(dir.to_string_lossy()));
            }
            if let Some(out) = spec
                .out
                .as_ref()
                .or_else(|| (!multi).then_some(args.out.as_ref()).flatten())
            {
                opts.insert("out".into(), json!(out));
            }
            if let Some(splits) = spec.splits.or(args.splits) {
                opts.insert("split".into(), json!(splits.to_string()));
            }
            if let Some(limit) = args.limit {
                opts.insert("max-download-limit".into(), json!(limit.to_string()));
            }
            if let Some(referer) = spec.referer.as_ref().or(args.referer.as_ref()) {
                opts.insert("referer".into(), json!(referer));
            }
            if let Some(ua) = spec.user_agent.as_ref().or(args.user_agent.as_ref()) {
                opts.insert("user-agent".into(), json!(ua));
            }
            if !args.no_proxy
                && let Some(ref proxy) = args.proxy
            {
                opts.insert("all-proxy".into(), json!(proxy));
            }
            let mut merged_headers = base_headers.clone();
            for (k, v) in &spec.headers {
                merged_headers.insert(k.clone(), v.clone());
            }
            if !merged_headers.is_empty() {
                let header_lines: Vec<String> = merged_headers
                    .iter()
                    .map(|(k, v)| format!("{k}: {v}"))
                    .collect();
                opts.insert("header".into(), json!(header_lines));
            }
            if let Some(policy) = args.explicit_conflict_policy() {
                match policy {
                    FileConflictPolicy::Overwrite => {
                        opts.insert("allow-overwrite".into(), json!("true"));
                        opts.insert("auto-file-renaming".into(), json!("false"));
                    }
                    FileConflictPolicy::Skip => {
                        opts.insert("allow-overwrite".into(), json!("false"));
                        opts.insert("auto-file-renaming".into(), json!("false"));
                    }
                    FileConflictPolicy::Rename => {
                        opts.insert("allow-overwrite".into(), json!("false"));
                        opts.insert("auto-file-renaming".into(), json!("true"));
                    }
                }
            }

            let res = match spec.target {
                DownloadTarget::Uri(url) => self
                    .call("aria2.addUri", vec![json!([url]), Value::Object(opts)])
                    .await
                    .map(|v| (v.as_str().unwrap_or("").to_string(), url)),
                DownloadTarget::TorrentFile(path) => match std::fs::read(&path) {
                    Ok(bytes) => {
                        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                        self.call(
                            "aria2.addTorrent",
                            vec![json!(b64), json!([]), Value::Object(opts)],
                        )
                        .await
                        .map(|v| {
                            (
                                v.as_str().unwrap_or("").to_string(),
                                path.display().to_string(),
                            )
                        })
                    }
                    Err(e) => Err(format!("读取种子文件失败 {}: {e}", path.display())),
                },
            };

            match res {
                Ok((gid, label)) => {
                    if !json_mode && !quiet {
                        let short = &gid[..gid.len().min(8)];
                        if std::io::stdout().is_terminal() {
                            println!(
                                "{} {}  {}",
                                style(" PUSH ").black().on_green().bold(),
                                style(&label).bold(),
                                style(format!("[{short}] 已推送至后台守护进程")).dim(),
                            );
                        } else {
                            println!("[PUSH] [{short}] {label}");
                        }
                    }
                    pushed.push(json!({ "gid": gid, "target": label }));
                }
                Err(err) => {
                    if std::io::stderr().is_terminal() {
                        eprintln!(
                            "{} {}",
                            style(" FAIL ").white().on_red().bold(),
                            style(&err).red(),
                        );
                    } else {
                        eprintln!("[FAIL] {err}");
                    }
                    failed += 1;
                }
            }
        }

        if json_mode {
            println!("{}", json!({ "pushed": pushed, "failed": failed }));
        }

        if failed > 0 {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        }
    }

    pub async fn show_status(&self, watch: bool, json_mode: bool) -> ExitCode {
        loop {
            match self.fetch_status_snapshot().await {
                Ok((stats, active, waiting, stopped)) => {
                    if watch && !json_mode {
                        print!("\x1b[2J\x1b[H");
                    }
                    print_daemon_status(&stats, &active, &waiting, &stopped, json_mode);
                }
                Err(err) => {
                    eprintln!("错误: {err}");
                    return ExitCode::FAILURE;
                }
            }

            if !watch {
                return ExitCode::SUCCESS;
            }

            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                _ = tokio::signal::ctrl_c() => return ExitCode::SUCCESS,
            }
        }
    }

    async fn fetch_status_snapshot(
        &self,
    ) -> Result<(Value, Vec<Value>, Vec<Value>, Vec<Value>), String> {
        let calls = vec![
            json!({ "methodName": "aria2.getGlobalStat", "params": self.with_token(vec![]) }),
            json!({ "methodName": "aria2.tellActive", "params": self.with_token(vec![]) }),
            json!({ "methodName": "aria2.tellWaiting", "params": self.with_token(vec![json!(0), json!(100)]) }),
            json!({ "methodName": "aria2.tellStopped", "params": self.with_token(vec![json!(0), json!(20)]) }),
        ];
        let res = self
            .call("system.multicall", vec![Value::Array(calls)])
            .await?;
        let arr = res
            .as_array()
            .ok_or_else(|| "无效的 system.multicall 响应".to_string())?;
        if arr.len() < 4 {
            return Err("不完整的状态查询响应".into());
        }

        let unwrap_item = |v: &Value| -> Result<Value, String> {
            if let Some(inner) = v.as_array().and_then(|a| a.first()) {
                Ok(inner.clone())
            } else if let Some(msg) = v["message"].as_str() {
                Err(format!("RPC 错误: {msg}"))
            } else {
                Err("未知的 multicall 项格式".into())
            }
        };

        let stats = unwrap_item(&arr[0])?;
        let active = unwrap_item(&arr[1])?
            .as_array()
            .cloned()
            .unwrap_or_default();
        let waiting = unwrap_item(&arr[2])?
            .as_array()
            .cloned()
            .unwrap_or_default();
        let stopped = unwrap_item(&arr[3])?
            .as_array()
            .cloned()
            .unwrap_or_default();
        Ok((stats, active, waiting, stopped))
    }

    async fn resolve_gid(&self, prefix: &str) -> Result<String, String> {
        let trimmed = prefix.trim();
        if trimmed.len() == 16 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
            return Ok(trimmed.to_ascii_lowercase());
        }
        let (_, active, waiting, stopped) = self.fetch_status_snapshot().await?;
        let matches: Vec<String> = active
            .iter()
            .chain(waiting.iter())
            .chain(stopped.iter())
            .filter_map(|t| t["gid"].as_str())
            .filter(|gid| gid.starts_with(trimmed))
            .map(str::to_string)
            .collect();

        match matches.len() {
            0 => Err(format!("未找到匹配 GID '{trimmed}' 的任务")),
            1 => Ok(matches[0].clone()),
            n => Err(format!(
                "GID 前缀 '{trimmed}' 匹配到 {n} 个任务，请提供更长前缀"
            )),
        }
    }

    pub async fn pause(&self, target: &str, json_mode: bool, quiet: bool) -> ExitCode {
        let res = if target.eq_ignore_ascii_case("all") {
            self.call("aria2.pauseAll", vec![]).await
        } else {
            match self.resolve_gid(target).await {
                Ok(gid) => self.call("aria2.pause", vec![json!(gid)]).await,
                Err(e) => Err(e),
            }
        };
        report_simple_result("已暂停", target, res, json_mode, quiet)
    }

    pub async fn resume(&self, target: &str, json_mode: bool, quiet: bool) -> ExitCode {
        let res = if target.eq_ignore_ascii_case("all") {
            self.call("aria2.unpauseAll", vec![]).await
        } else {
            match self.resolve_gid(target).await {
                Ok(gid) => self.call("aria2.unpause", vec![json!(gid)]).await,
                Err(e) => Err(e),
            }
        };
        report_simple_result("已恢复", target, res, json_mode, quiet)
    }

    pub async fn remove(&self, gid_prefix: &str, json_mode: bool, quiet: bool) -> ExitCode {
        let res = match self.resolve_gid(gid_prefix).await {
            Ok(gid) => self.call("aria2.remove", vec![json!(gid)]).await,
            Err(e) => Err(e),
        };
        report_simple_result("已移除", gid_prefix, res, json_mode, quiet)
    }

    pub async fn purge(&self, json_mode: bool, quiet: bool) -> ExitCode {
        let res = self.call("aria2.purgeDownloadResult", vec![]).await;
        report_simple_result("已清理历史记录", "stopped", res, json_mode, quiet)
    }
}

fn report_simple_result(
    action: &str,
    target: &str,
    res: Result<Value, String>,
    json_mode: bool,
    quiet: bool,
) -> ExitCode {
    match res {
        Ok(val) => {
            if json_mode {
                println!("{}", json!({ "ok": true, "result": val }));
            } else if !quiet {
                if std::io::stdout().is_terminal() {
                    println!(
                        "{} {}  {}",
                        style(" DONE ").black().on_green().bold(),
                        style(action).bold(),
                        style(target).dim(),
                    );
                } else {
                    println!("[DONE] {action}: {target}");
                }
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            if json_mode {
                println!("{}", json!({ "ok": false, "error": err }));
            } else {
                eprintln!("错误: {err}");
            }
            ExitCode::FAILURE
        }
    }
}
