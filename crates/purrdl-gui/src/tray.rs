use crate::format::format_speed;
use crate::notify::NotifyClickAction;
use std::sync::Arc;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[path = "icon.rs"]
mod icon;

pub use purrdl_core::PostCompleteAction as TrayPostAction;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayCommand {
    ShowWindow,
    NewDownload,
    OpenTargets(Vec<String>),
    OpenDownloadDir,
    PauseAll,
    ResumeAll,
    SetSpeedLimit(u64),
    SetPostAction(TrayPostAction),
    Sleep,
    Shutdown,
    CancelShutdown,
    UpdateTooltip {
        active_count: usize,
        down_bps: u64,
        up_bps: u64,
    },
    Notify {
        title: String,
        body: String,
        is_error: bool,
        click_action: NotifyClickAction,
    },
    Quit,
}

pub fn init_tray_icon(
    tx: async_channel::Sender<TrayCommand>,
    wake_loop: Arc<dyn Fn() + Send + Sync>,
) -> Option<TrayIcon> {
    let mut commands = Vec::new();
    let mut item = |label: &str, command| {
        let item = MenuItem::new(label, true, None);
        commands.push((item.id().clone(), command));
        item
    };

    let speed = Submenu::new("全局限速", true);
    for (label, mb) in [
        ("不限速", 0),
        ("1 MB/s", 1),
        ("5 MB/s", 5),
        ("10 MB/s", 10),
        ("20 MB/s", 20),
    ] {
        let _ = speed.append(&item(label, TrayCommand::SetSpeedLimit(mb * 1024 * 1024)));
    }
    let after = Submenu::new("全部完成后", true);
    for (label, action) in [
        ("无操作", TrayPostAction::None),
        ("退出 PurrDL", TrayPostAction::Quit),
        ("系统睡眠", TrayPostAction::Sleep),
        ("自动关机", TrayPostAction::Shutdown),
    ] {
        let _ = after.append(&item(label, TrayCommand::SetPostAction(action)));
    }
    #[cfg(windows)]
    let _ = after.append(&item("取消关机倒计时", TrayCommand::CancelShutdown));
    let menu = Menu::new();
    if let Err(err) = menu.append_items(&[
        &item("显示 PurrDL 主窗口", TrayCommand::ShowWindow),
        &item("新建下载任务", TrayCommand::NewDownload),
        &item("打开默认下载目录", TrayCommand::OpenDownloadDir),
        &PredefinedMenuItem::separator(),
        &item("全部暂停", TrayCommand::PauseAll),
        &item("全部继续", TrayCommand::ResumeAll),
        &speed,
        &after,
        &PredefinedMenuItem::separator(),
        &item("退出 PurrDL", TrayCommand::Quit),
    ]) {
        tracing::error!("failed to populate tray menu: {err}");
    }

    let menu_tx = tx.clone();
    let menu_wake = Arc::clone(&wake_loop);
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        if let Some((_, cmd)) = commands.iter().find(|(id, _)| *id == event.id) {
            let _ = menu_tx.try_send(cmd.clone());
            menu_wake();
        }
    })));

    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| match event {
        TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        }
        | TrayIconEvent::DoubleClick {
            button: MouseButton::Left,
            ..
        } => {
            let _ = tx.try_send(TrayCommand::ShowWindow);
            wake_loop();
        }
        _ => {}
    }));

    let (rgba, w, h) = purrdl_icon_rgba();
    let icon = Icon::from_rgba(rgba, w, h).expect("valid 32x32 RGBA icon");
    match TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip("PurrDL — 多线程后台下载器")
        .with_icon(icon)
        .build()
    {
        Ok(tray) => Some(tray),
        Err(err) => {
            tracing::error!("failed to initialize system tray icon: {err}");
            None
        }
    }
}

pub fn update_tray_tooltip(
    tray: Option<&TrayIcon>,
    active_count: usize,
    down_bps: u64,
    up_bps: u64,
) {
    if let Some(tray) = tray {
        let text = format!(
            "PurrDL — {active_count} 个活跃任务\n↓ {}  ↑ {}",
            format_speed(down_bps),
            format_speed(up_bps)
        );
        if let Err(err) = tray.set_tooltip(Some(text)) {
            tracing::debug!("failed to update tray tooltip: {err}");
        }
    }
}

pub fn purrdl_icon_rgba_sized(size: u32) -> (Vec<u8>, u32, u32) {
    icon::render(size)
}

pub fn purrdl_icon_rgba() -> (Vec<u8>, u32, u32) {
    purrdl_icon_rgba_sized(32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_has_transparent_edges_coverage_and_white_arrow() {
        assert_eq!(purrdl_icon_rgba(), purrdl_icon_rgba_sized(32));
        for size in [16, 27, 32, 48, 64, 128, 256] {
            let (rgba, w, h) = purrdl_icon_rgba_sized(size);
            assert_eq!((w, h), (size, size));
            assert_eq!(rgba.len(), (w * h * 4) as usize);
            assert_eq!(&rgba[..4], &[0; 4]);
            let center = ((h / 2 * w + w / 2) * 4) as usize;
            assert_eq!(&rgba[center..center + 4], &[255; 4]);
            assert!(
                rgba.as_chunks::<4>()
                    .0
                    .iter()
                    .any(|p| (1..255).contains(&p[3]) && p[2] > 220)
            );
        }
    }

    #[test]
    fn resource_frames_match_runtime_pixels_and_masks() {
        let ico = include_bytes!(concat!(env!("OUT_DIR"), "/purrdl.ico"));
        assert_eq!(&ico[..6], &[0, 0, 1, 0, 4, 0]);
        let le = |at| u32::from_le_bytes(ico[at..at + 4].try_into().unwrap()) as usize;
        let mut offset = 6 + 4 * 16;
        for (i, n) in [16usize, 32, 48, 256].into_iter().enumerate() {
            let entry = 6 + 16 * i;
            assert_eq!(
                &ico[entry..entry + 8],
                &[n as u8, n as u8, 0, 0, 1, 0, 32, 0]
            );
            assert_eq!(le(entry + 12), offset);
            assert_eq!((le(offset), le(offset + 4), le(offset + 8)), (40, n, 2 * n));
            let stride = n.div_ceil(32) * 4;
            assert_eq!(le(entry + 8), 40 + n * (4 * n + stride));
            let pixels = offset + 40;
            let mask = pixels + n * n * 4;
            let (rgba, _, _) = purrdl_icon_rgba_sized(n as u32);
            for (index, &[r, g, b, a]) in rgba.as_chunks::<4>().0.iter().enumerate() {
                let (x, y) = (index % n, n - 1 - index / n);
                let pixel = pixels + (y * n + x) * 4;
                assert_eq!(&ico[pixel..pixel + 4], &[b, g, r, a]);
                assert_eq!(
                    ico[mask + y * stride + x / 8] & (0x80 >> (x % 8)) != 0,
                    a == 0
                );
            }
            offset += le(entry + 8);
        }
        assert_eq!(offset, ico.len());
    }
}
