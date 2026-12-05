mod cli;
mod direct;
mod display;
mod input_file;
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

    rt.block_on(async move {
        if let Some(cmd) = cli.command {
            let client = match RpcClient::resolve(cli.rpc_url.as_deref(), cli.rpc_secret.as_deref())
            {
                Ok(c) => c,
                Err(err) => {
                    eprintln!("错误: {err}");
                    return ExitCode::FAILURE;
                }
            };
            return match cmd {
                Command::Status { watch } => client.show_status(watch, cli.json).await,
                Command::Pause { target } => client.pause(&target, cli.json, cli.quiet).await,
                Command::Resume { target } => client.resume(&target, cli.json, cli.quiet).await,
                Command::Rm { gid } => client.remove(&gid, cli.json, cli.quiet).await,
                Command::Purge => client.purge(cli.json, cli.quiet).await,
            };
        }

        let targets =
            match resolve_targets(&cli.download.targets, cli.download.input_file.as_deref()) {
                Ok(t) => t,
                Err(err) => {
                    eprintln!("错误: {err}");
                    return ExitCode::FAILURE;
                }
            };

        if targets.is_empty() {
            let _ = Cli::command().print_help();
            eprintln!();
            return ExitCode::from(2);
        }

        if cli.download.daemon {
            let client = match RpcClient::resolve(cli.rpc_url.as_deref(), cli.rpc_secret.as_deref())
            {
                Ok(c) => c,
                Err(err) => {
                    eprintln!("错误: {err}");
                    return ExitCode::FAILURE;
                }
            };
            client
                .push_targets(targets, &cli.download, cli.json, cli.quiet)
                .await
        } else {
            direct::run_direct(targets, &cli.download, cli.json, cli.quiet).await
        }
    })
}
