use clap::{Args, Parser, Subcommand, ValueEnum};
use purrdl_core::FileConflictPolicy;
use purrdl_core::bt::is_magnet_url;
use purrdl_core::format::parse_size;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Parser, Debug)]
#[command(
    name = "pdl",
    version,
    about = "PurrDL — 极速多线程启发式 & BitTorrent 命令行下载器",
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    #[command(flatten)]
    pub download: DownloadArgs,

    /// 覆盖 Aria2 JSON-RPC 接口地址（默认读取 PURRDL_RPC_URL 或自动发现后台守护进程）
    #[arg(long, global = true)]
    pub rpc_url: Option<String>,

    /// 覆盖 Aria2 JSON-RPC Secret Token（默认读取 PURRDL_RPC_SECRET 或自动发现后台守护进程）
    #[arg(long, global = true)]
    pub rpc_secret: Option<String>,

    /// 输出结构化 JSON（便于脚本解析）
    #[arg(long, global = true)]
    pub json: bool,

    /// 静默模式（仅在出错时输出）
    #[arg(short, long, global = true)]
    pub quiet: bool,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// 查看后台守护进程下载队列与实时速率
    Status {
        /// 持续刷新状态面板（按 Ctrl+C 退出）
        #[arg(short, long)]
        watch: bool,
    },
    /// 暂停后台任务（支持 GID 前缀或 `all`）
    Pause {
        /// 任务 GID（支持前缀匹配）或 `all`
        target: String,
    },
    /// 恢复后台任务（支持 GID 前缀或 `all`）
    Resume {
        /// 任务 GID（支持前缀匹配）或 `all`
        target: String,
    },
    /// 移除后台任务记录
    #[command(alias = "remove")]
    Rm {
        /// 任务 GID（支持前缀匹配）
        gid: String,
    },
    /// 清理所有已完成 / 失败的历史任务记录
    Purge,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictArg {
    Skip,
    Rename,
    Overwrite,
}

impl From<ConflictArg> for FileConflictPolicy {
    fn from(value: ConflictArg) -> Self {
        match value {
            ConflictArg::Skip => FileConflictPolicy::Skip,
            ConflictArg::Rename => FileConflictPolicy::Rename,
            ConflictArg::Overwrite => FileConflictPolicy::Overwrite,
        }
    }
}

#[derive(Args, Debug, Default)]
pub struct DownloadArgs {
    /// 下载目标：HTTP/HTTPS 链接、magnet:? 磁力链接或本地 .torrent 文件路径
    pub targets: Vec<String>,

    /// 从文本文件读取批量链接（每行一条，支持 `#` 注释）
    #[arg(short = 'i', long)]
    pub input_file: Option<PathBuf>,

    /// 保存目录（直连模式默认当前目录；--daemon 模式不传则使用守护进程默认目录）
    #[arg(short = 'd', long)]
    pub dir: Option<PathBuf>,

    /// 自定义保存文件名（单条链接时生效）
    #[arg(short = 'o', long)]
    pub out: Option<String>,

    /// 覆盖已存在的同名文件（默认跳过同名文件）
    #[arg(short = 'f', long, conflicts_with_all = ["rename", "on_conflict"])]
    pub force: bool,

    /// 遇到同名文件时自动加序号重命名，例如 file (1).bin
    #[arg(long, conflicts_with_all = ["force", "on_conflict"])]
    pub rename: bool,

    /// 同名文件处理策略：skip（默认）/ rename / overwrite
    #[arg(long, value_enum, conflicts_with_all = ["force", "rename"])]
    pub on_conflict: Option<ConflictArg>,

    /// 手动指定固定并发线程数 (1-32；指定后自动关闭启发式)
    #[arg(short = 's', long, value_parser = clap::value_parser!(u64).range(1..=32))]
    pub splits: Option<u64>,

    /// 关闭三层启发式自动并发，回退固定线程模式
    #[arg(long)]
    pub no_heuristic: bool,

    /// 最大同时下载任务数 (1-32)
    #[arg(short = 'j', long, default_value_t = 3, value_parser = clap::value_parser!(u64).range(1..=32))]
    pub max_concurrent: u64,

    /// 下载限速，例如 512K、5M、0（不限速）
    #[arg(long, value_parser = parse_size)]
    pub limit: Option<u64>,

    /// BitTorrent 上传限速，例如 256K、2M、0（不限速）
    #[arg(long, value_parser = parse_size)]
    pub upload_limit: Option<u64>,

    /// BitTorrent 下载完成后继续做种（直到按 Ctrl+C 结束）
    #[arg(long)]
    pub seed: bool,

    /// 禁用 BitTorrent DHT 网络
    #[arg(long)]
    pub no_dht: bool,

    /// BitTorrent 监听端口（0 表示系统自动分配）
    #[arg(long)]
    pub bt_port: Option<u16>,

    /// 自定义 HTTP 请求头（可重复传入），例如 -H "Cookie: sid=1"
    #[arg(short = 'H', long = "header")]
    pub headers: Vec<String>,

    /// 自定义 HTTP Referer
    #[arg(long)]
    pub referer: Option<String>,

    /// 自定义 User-Agent
    #[arg(long)]
    pub user_agent: Option<String>,

    /// 代理地址，例如 http://127.0.0.1:7890 或 socks5://127.0.0.1:1080
    #[arg(long)]
    pub proxy: Option<String>,

    /// 推送到后台运行中的 PurrDL 守护进程（通过 Aria2 JSON-RPC）
    #[arg(short = 'D', long)]
    pub daemon: bool,

    /// 自定义 CLI 状态数据库路径（隐藏参数，供高级用法或测试隔离使用）
    #[arg(long, hide = true)]
    pub state_db: Option<PathBuf>,
}

impl DownloadArgs {
    pub fn explicit_conflict_policy(&self) -> Option<FileConflictPolicy> {
        if self.force {
            Some(FileConflictPolicy::Overwrite)
        } else if self.rename {
            Some(FileConflictPolicy::Rename)
        } else {
            self.on_conflict.map(Into::into)
        }
    }

    pub fn conflict_policy(&self) -> FileConflictPolicy {
        self.explicit_conflict_policy()
            .unwrap_or(FileConflictPolicy::Skip)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadTarget {
    Uri(String),
    TorrentFile(PathBuf),
}

pub fn resolve_targets(
    raw_targets: &[String],
    input_file: Option<&Path>,
) -> Result<Vec<DownloadTarget>, String> {
    let mut raw_list: Vec<String> = raw_targets.to_vec();

    if let Some(path) = input_file {
        let content = std::fs::read_to_string(path)
            .map_err(|e| format!("无法读取链接清单文件 {}: {e}", path.display()))?;
        for line in content.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() && !trimmed.starts_with('#') {
                raw_list.push(trimmed.to_string());
            }
        }
    }

    let mut out = Vec::with_capacity(raw_list.len());
    for raw in raw_list {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        out.push(classify_target(trimmed)?);
    }
    Ok(out)
}

pub fn classify_target(raw: &str) -> Result<DownloadTarget, String> {
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || is_magnet_url(raw) {
        return Ok(DownloadTarget::Uri(raw.to_string()));
    }

    let path = PathBuf::from(raw);
    let is_torrent_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("torrent"));

    if is_torrent_ext {
        if !path.is_file() {
            return Err(format!("找不到本地种子文件: {}", path.display()));
        }
        return Ok(DownloadTarget::TorrentFile(path));
    }

    Err(format!(
        "不支持的下载目标 '{raw}'（仅支持 http://、https://、magnet:? 或本地 .torrent 文件）"
    ))
}

pub fn parse_headers(raw_headers: &[String]) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    for line in raw_headers {
        let Some((k, v)) = line.split_once(':') else {
            return Err(format!("无效请求头 '{line}'（格式应为 \"Name: Value\"）"));
        };
        let key = k.trim();
        let val = v.trim();
        if key.is_empty() {
            return Err(format!("请求头名称不能为空: '{line}'"));
        }
        map.insert(key.to_string(), val.to_string());
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_http_magnet_and_torrent() {
        assert_eq!(
            classify_target("https://example.com/a.zip").unwrap(),
            DownloadTarget::Uri("https://example.com/a.zip".into())
        );
        assert_eq!(
            classify_target("magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862")
                .unwrap(),
            DownloadTarget::Uri(
                "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862".into()
            )
        );
        assert!(classify_target("ftp://example.com/file.bin").is_err());
        assert!(classify_target("missing.torrent").is_err());

        let tmp = tempfile::tempdir().unwrap();
        let tor = tmp.path().join("sample.torrent");
        std::fs::write(&tor, b"dummy").unwrap();
        assert_eq!(
            classify_target(tor.to_str().unwrap()).unwrap(),
            DownloadTarget::TorrentFile(tor)
        );
    }

    #[test]
    fn parses_input_file_and_headers() {
        let tmp = tempfile::tempdir().unwrap();
        let list_path = tmp.path().join("urls.txt");
        std::fs::write(
            &list_path,
            "# comment\n\nhttps://example.com/1.bin\n  https://example.com/2.bin  \n",
        )
        .unwrap();

        let targets = resolve_targets(&[], Some(&list_path)).unwrap();
        assert_eq!(targets.len(), 2);

        let headers = parse_headers(&[
            "Cookie: a=1; b=2".into(),
            "Authorization: Bearer xyz".into(),
        ])
        .unwrap();
        assert_eq!(headers.get("Cookie").map(String::as_str), Some("a=1; b=2"));
        assert!(parse_headers(&["InvalidHeaderNoColon".into()]).is_err());
    }
}
