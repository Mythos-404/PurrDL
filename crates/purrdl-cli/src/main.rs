mod cli;
mod direct;
mod display;
mod input_file;
mod local_files;
mod rpc_client;
mod status_table;

use clap::{CommandFactory, Parser};
use cli::{Cli, Command};
use input_file::resolve_targets;
use rpc_client::RpcClient;
use std::process::ExitCode;
use tracing_subscriber::EnvFilter;

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .init();

    let cli = Cli::parse();
    if cli.command.is_some() && cli.download.is_some() {
        eprintln!("错误: 下载目标和下载选项不能与子命令同时使用");
        return ExitCode::from(2);
    }

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(8)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("错误: 无法初始化异步运行时: {err}");
            return ExitCode::FAILURE;
        }
    };

    match rt.block_on(run(cli)) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("错误: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<ExitCode, String> {
    let client = || RpcClient::resolve(cli.rpc_url.as_deref(), cli.rpc_secret.as_deref());
    if let Some(cmd) = cli.command {
        return Ok(match cmd {
            Command::Completions { shell } => {
                clap_complete::generate(shell, &mut Cli::command(), "pdl", &mut std::io::stdout());
                ExitCode::SUCCESS
            }
            Command::Info { gid } => client()?.show_info(&gid, cli.json).await,
            Command::Status { watch } => client()?.show_status(watch, cli.json).await,
            Command::Pause { target } => client()?.pause(&target, cli.json, cli.quiet).await,
            Command::Resume { target } => client()?.resume(&target, cli.json, cli.quiet).await,
            Command::Rm { gid, delete_files } => {
                client()?
                    .remove(&gid, delete_files, cli.json, cli.quiet)
                    .await
            }
            Command::Purge => client()?.purge(cli.json, cli.quiet).await,
        });
    }

    let args = cli.download.unwrap_or_default();
    let targets = resolve_targets(&args.targets, args.input_file.as_deref())?;
    if targets.is_empty() {
        let _ = Cli::command().print_help();
        eprintln!();
        return Ok(ExitCode::from(2));
    }

    Ok(if args.daemon {
        client()?
            .push_targets(targets, &args, cli.json, cli.quiet)
            .await
    } else {
        direct::run_direct(targets, &args, cli.json, cli.quiet).await
    })
}
