use crate::input_file::{TargetSpec, parse_headers, parse_select_file_ranges, split_tracker_list};
use clap::{Args, Parser, Subcommand, ValueEnum};
use purrdl_core::format::parse_size;
use purrdl_core::{ChecksumSpec, FileConflictPolicy};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "pdl",
    version,
    about = "PurrDL — 极速多线程启发式 & BitTorrent 命令行下载器",
    override_usage = "pdl [OPTIONS] [TARGETS]...\n       pdl [GLOBAL OPTIONS] <COMMAND>"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    // Track explicit download arguments separately: global --json/--rpc-url may
    // precede subcommands, but download-only flags must never be silently ignored.
    #[command(flatten)]
    pub download: Option<DownloadArgs>,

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
    /// 生成终端 Shell 自动补全脚本 (powershell / bash / zsh / fish / elvish)
    Completions {
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
    /// 查看后台守护进程指定任务的详细状态、文件列表、镜像源与错误信息
    Info {
        /// 任务 GID（支持前缀匹配）
        gid: String,
    },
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
        /// 同时删除本地已下载的数据文件与临时文件
        #[arg(short = 'F', long)]
        delete_files: bool,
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

    /// 从文本文件读取批量链接（- 表示标准输入，支持 # 注释及 aria2 缩进式局部选项）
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

    /// 忽略并清除本地未完成断点，从头重新下载
    #[arg(long)]
    pub no_resume: bool,

    /// 手动指定固定并发线程数 (1-32；指定后自动关闭启发式)
    #[arg(short = 's', long, value_parser = clap::value_parser!(u64).range(1..=32))]
    pub splits: Option<u64>,

    /// 启发式动态并发最大线程上限 (2-32；保持启发式开启)
    #[arg(
        long,
        value_parser = clap::value_parser!(u64).range(2..=32),
        conflicts_with_all = ["splits", "no_heuristic"]
    )]
    pub max_splits: Option<u64>,

    /// 关闭三层启发式自动并发，回退固定线程模式
    #[arg(long)]
    pub no_heuristic: bool,

    /// 最大同时下载任务数 (1-32)
    #[arg(short = 'j', long, default_value_t = 3, value_parser = clap::value_parser!(u64).range(1..=32))]
    pub max_concurrent: u64,

    /// 连接与读取停滞超时秒数 (3-300，默认 12)
    #[arg(long, value_parser = clap::value_parser!(u64).range(3..=300))]
    pub timeout: Option<u64>,

    /// 单任务失败后的自动重试次数 (0-20，默认 0)
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u64).range(0..=20))]
    pub retries: u64,

    /// 任务重试等待秒数 (0-60，默认 2)
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u64).range(0..=60))]
    pub retry_wait: u64,

    /// 下载限速，例如 512K、5M、0（不限速）
    #[arg(long, value_parser = parse_size)]
    pub limit: Option<u64>,

    /// 下载完成后校验文件哈希，例如 sha-256=... / md5=... 或直接填 64/40/32 位十六进制值
    #[arg(long)]
    pub checksum: Option<String>,

    /// 多文件种子选集下载（1 起始序号，例如 "1,3-5"）
    #[arg(long)]
    pub select_file: Option<String>,

    /// 附加 BitTorrent Tracker 地址（可重复传入或逗号分隔）
    #[arg(long = "bt-tracker")]
    pub bt_trackers: Vec<String>,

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

    /// 自定义 HTTP 请求头（可重复传入），例如 -H "Authorization: Bearer ..."
    #[arg(short = 'H', long = "header")]
    pub headers: Vec<String>,

    /// 便捷传入 HTTP Cookie（等价于 -H "Cookie: ..."）
    #[arg(short = 'b', long)]
    pub cookie: Option<String>,

    /// 自定义 HTTP Referer
    #[arg(short = 'e', long)]
    pub referer: Option<String>,

    /// 自定义 User-Agent
    #[arg(short = 'A', long)]
    pub user_agent: Option<String>,

    /// 代理地址，例如 http://127.0.0.1:7890 或 socks5://127.0.0.1:1080
    #[arg(short = 'x', long, conflicts_with = "no_proxy")]
    pub proxy: Option<String>,

    /// 显式禁用代理（绕过系统代理与环境变量代理）
    #[arg(long, conflicts_with = "proxy")]
    pub no_proxy: bool,

    /// 推送到后台运行中的 PurrDL 守护进程（通过 Aria2 JSON-RPC）
    #[arg(short = 'D', long)]
    pub daemon: bool,

    /// 自定义 CLI 状态数据库路径（隐藏参数，供高级用法或测试隔离使用）
    #[arg(long, hide = true)]
    pub state_db: Option<PathBuf>,
}

impl DownloadArgs {
    /// Resolve defaults before either backend starts work; local directives take precedence.
    pub fn prepare_targets(&self, targets: &mut [TargetSpec]) -> Result<(), String> {
        let headers = parse_headers(&self.headers, self.cookie.as_deref())?;
        let selection = self
            .select_file
            .as_deref()
            .map(parse_select_file_ranges)
            .transpose()
            .map_err(|e| format!("--select-file: {e}"))?;
        let trackers: Vec<_> = self
            .bt_trackers
            .iter()
            .flat_map(|raw| split_tracker_list(raw))
            .collect();

        if let [single] = targets {
            if let Some(raw) = &self.checksum {
                let checksum = ChecksumSpec::parse(raw).map_err(|e| format!("--checksum: {e}"))?;
                single.checksum.get_or_insert(checksum);
            }
            if single.out.is_none() {
                single.out.clone_from(&self.out);
            }
        }
        for spec in targets {
            if spec.select_files.is_none() {
                spec.select_files.clone_from(&selection);
            }
            spec.bt_trackers.splice(..0, trackers.iter().cloned());
            for (key, value) in &headers {
                spec.headers
                    .entry(key.clone())
                    .or_insert_with(|| value.clone());
            }
        }
        Ok(())
    }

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
