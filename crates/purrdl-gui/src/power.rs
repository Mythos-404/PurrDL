//! One-shot power actions requested from the desktop tray.

#[cfg(windows)]
pub fn trigger_system_sleep() -> Result<(), String> {
    #[link(name = "powrprof")]
    unsafe extern "system" {
        fn SetSuspendState(hibernate: u8, force: u8, disable_wake_events: u8) -> u8;
    }
    if unsafe { SetSuspendState(0, 0, 0) } == 0 {
        return Err(format!(
            "SetSuspendState failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(any(windows, test))]
fn shutdown_command(delay: Option<u32>) -> std::process::Command {
    let mut cmd = std::process::Command::new("shutdown.exe");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    if let Some(secs) = delay {
        cmd.args([
            "/s",
            "/t",
            &secs.to_string(),
            "/c",
            "PurrDL: 全部下载任务已完成，系统即将自动关机（运行 shutdown /a 可取消）",
        ]);
    } else {
        cmd.arg("/a");
    }
    cmd
}

#[cfg(windows)]
fn run_shutdown(delay: Option<u32>) -> Result<(), String> {
    let output = shutdown_command(delay)
        .output()
        .map_err(|err| format!("shutdown.exe: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "shutdown.exe ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

#[cfg(windows)]
pub fn schedule_system_shutdown(delay_secs: u32) -> Result<(), String> {
    run_shutdown(Some(delay_secs))
}

#[cfg(windows)]
pub fn abort_system_shutdown() -> Result<(), String> {
    run_shutdown(None)
}

#[cfg(not(windows))]
pub fn trigger_system_sleep() -> Result<(), String> {
    Err("System sleep is only supported on Windows".into())
}

#[cfg(not(windows))]
pub fn schedule_system_shutdown(_: u32) -> Result<(), String> {
    Err("System shutdown is only supported on Windows".into())
}

#[cfg(not(windows))]
pub fn abort_system_shutdown() -> Result<(), String> {
    Err("Shutdown cancellation is only supported on Windows".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_uses_seconds_and_a_single_comment_argument() {
        for delay in [0, 60, u32::MAX] {
            let command = shutdown_command(Some(delay));
            assert_eq!(command.get_program(), "shutdown.exe");
            let args: Vec<_> = command.get_args().collect();
            assert_eq!(args.len(), 5);
            assert_eq!(&args[..4], &["/s", "/t", &delay.to_string(), "/c"]);
            assert_eq!(
                args[4],
                "PurrDL: 全部下载任务已完成，系统即将自动关机（运行 shutdown /a 可取消）"
            );
        }
    }

    #[test]
    fn cancel_has_no_shutdown_flags() {
        assert_eq!(
            shutdown_command(None).get_args().collect::<Vec<_>>(),
            ["/a"]
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn unsupported_platform_never_starts_a_process() {
        assert!(trigger_system_sleep().is_err());
        assert!(schedule_system_shutdown(30).is_err());
        assert!(abort_system_shutdown().is_err());
    }
}
