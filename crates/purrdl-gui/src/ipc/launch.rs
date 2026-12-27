//! Second-instance shell activations must work even when the optional HTTP RPC
//! server is off. This local, session-scoped pipe can only open the confirmation
//! dialog or focus the UI. It neither exposes the UI token nor accepts engine calls.

use crate::cli_args::GuiCliArgs;
use crate::tray::TrayCommand;
use std::io::{self, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

const MAX_BYTES: usize = 256 * 1024;

fn pipe_name() -> String {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ProcessIdToSessionId(pid: u32, session: *mut u32) -> i32;
    }
    let mut session = 0;
    unsafe { ProcessIdToSessionId(std::process::id(), &mut session) };
    format!(r"\\.\pipe\io.purrdl.desktop.launch.{session}")
}

pub fn forward(args: &GuiCliArgs) -> io::Result<()> {
    let name = pipe_name();
    // The first process may still be acquiring the database / starting Tokio.
    for _ in 0..40 {
        match send(&name, args) {
            Err(err) if matches!(err.raw_os_error(), Some(2 | 231)) => {
                std::thread::sleep(Duration::from_millis(50));
            }
            result => return result,
        }
    }
    Err(io::ErrorKind::TimedOut.into())
}

fn send(name: &str, args: &GuiCliArgs) -> io::Result<()> {
    let mut pipe = std::fs::OpenOptions::new()
        .write(true)
        .security_qos_flags(0) // SECURITY_ANONYMOUS: no client impersonation.
        .open(name)?;
    let bytes = serde_json::to_vec(&(args.open_new_dialog, &args.targets))?;
    if bytes.len() > MAX_BYTES {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    pipe.write_all(&(bytes.len() as u32).to_le_bytes())?;
    pipe.write_all(&bytes)
}

async fn receive(pipe: &mut NamedPipeServer) -> io::Result<TrayCommand> {
    let len = pipe.read_u32_le().await? as usize;
    if len > MAX_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; len];
    pipe.read_exact(&mut bytes).await?;
    let (new_task, targets): (bool, Vec<String>) = serde_json::from_slice(&bytes)?;
    let args = GuiCliArgs::parse_from(std::iter::once("--".into()).chain(targets));
    Ok(if !args.targets.is_empty() {
        TrayCommand::OpenTargets(args.targets)
    } else if new_task {
        TrayCommand::NewDownload
    } else {
        TrayCommand::ShowWindow
    })
}

pub async fn listen(tx: async_channel::Sender<TrayCommand>, wake: Arc<dyn Fn() + Send + Sync>) {
    if let Err(err) = serve(&pipe_name(), tx, wake).await {
        tracing::warn!("PurrDL shell activation pipe unavailable: {err}");
    }
}

async fn serve(
    name: &str,
    tx: async_channel::Sender<TrayCommand>,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> io::Result<()> {
    let mut pipe = ServerOptions::new()
        .first_pipe_instance(true)
        .reject_remote_clients(true)
        .access_outbound(false)
        .in_buffer_size(MAX_BYTES as u32 + 4)
        .create(name)?;
    loop {
        pipe.connect().await?;
        let request = tokio::time::timeout(Duration::from_secs(2), receive(&mut pipe)).await;
        pipe.disconnect()?;
        if let Ok(Ok(cmd)) = request {
            if tx.send(cmd).await.is_err() {
                return Ok(());
            }
            wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn forwards_consecutive_launches_without_http_rpc() {
        let name = format!(r"\\.\pipe\purrdl-test-{}", rand::random::<u64>());
        let (tx, rx) = async_channel::bounded(4);
        let server_name = name.clone();
        let server = tokio::spawn(async move { serve(&server_name, tx, Arc::new(|| {})).await });
        for (arg, expected) in [
            ("--new-task", TrayCommand::NewDownload),
            (
                "magnet:?dn=猫",
                TrayCommand::OpenTargets(vec!["magnet:?dn=猫".into()]),
            ),
            ("--minimized", TrayCommand::ShowWindow),
        ] {
            let args = GuiCliArgs::parse_from([arg.to_owned()]);
            tokio::time::timeout(Duration::from_secs(3), async {
                while send(&name, &args).is_err() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                assert_eq!(rx.recv().await.unwrap(), expected);
            })
            .await
            .unwrap();
        }
        server.abort();
    }
}
