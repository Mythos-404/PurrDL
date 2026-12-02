use crate::notify::NotifyClickAction;
use std::sync::Arc;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayCommand {
    ShowWindow,
    NewDownload,
    PauseAll,
    ResumeAll,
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
    let menu = Menu::new();
    let show_item = MenuItem::new("显示 PurrDL 主窗口", true, None);
    let new_item = MenuItem::new("新建下载任务", true, None);
    let pause_item = MenuItem::new("全部暂停", true, None);
    let resume_item = MenuItem::new("全部继续", true, None);
    let quit_item = MenuItem::new("退出 PurrDL", true, None);

    let _ = menu.append(&show_item);
    let _ = menu.append(&new_item);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&pause_item);
    let _ = menu.append(&resume_item);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&quit_item);

    let show_id = show_item.id().clone();
    let new_id = new_item.id().clone();
    let pause_id = pause_item.id().clone();
    let resume_id = resume_item.id().clone();
    let quit_id = quit_item.id().clone();

    let menu_tx = tx.clone();
    let menu_wake = Arc::clone(&wake_loop);
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        let cmd = if event.id == show_id {
            Some(TrayCommand::ShowWindow)
        } else if event.id == new_id {
            Some(TrayCommand::NewDownload)
        } else if event.id == pause_id {
            Some(TrayCommand::PauseAll)
        } else if event.id == resume_id {
            Some(TrayCommand::ResumeAll)
        } else if event.id == quit_id {
            Some(TrayCommand::Quit)
        } else {
            None
        };
        if let Some(cmd) = cmd {
            let _ = menu_tx.try_send(cmd);
            menu_wake();
        }
    })));

    let click_tx = tx;
    let click_wake = wake_loop;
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
            let _ = click_tx.try_send(TrayCommand::ShowWindow);
            click_wake();
        }
        _ => {}
    }));

    let icon = build_purrdl_rgba_icon();
    match TrayIconBuilder::new()
        .with_menu(Box::new(menu))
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

pub fn purrdl_icon_rgba() -> (Vec<u8>, u32, u32) {
    const W: usize = 32;
    const H: usize = 32;
    let mut rgba = vec![0u8; W * H * 4];

    for y in 0..H {
        for x in 0..W {
            let idx = (y * W + x) * 4;
            let xf = x as f32 + 0.5;
            let yf = y as f32 + 0.5;

            let in_body = in_rounded_rect(xf, yf, 2.0, 7.0, 28.0, 23.0, 7.0);
            let in_left_ear = point_in_triangle(xf, yf, (4.0, 12.0), (6.5, 2.0), (13.5, 9.0));
            let in_right_ear = point_in_triangle(xf, yf, (28.0, 12.0), (25.5, 2.0), (18.5, 9.0));

            if in_body || in_left_ear || in_right_ear {
                let t = (yf / H as f32).clamp(0.0, 1.0);
                let mut r = (99.0 + (124.0 - 99.0) * t) as u8;
                let mut g = (102.0 + (58.0 - 102.0) * t) as u8;
                let mut b = (241.0 + (237.0 - 241.0) * t) as u8;
                let a = 255u8;

                let in_stem = (14.2..=17.8).contains(&xf) && (11.5..=20.0).contains(&yf);
                let in_head = point_in_triangle(xf, yf, (10.5, 18.5), (21.5, 18.5), (16.0, 25.0));
                let in_base = (10.5..=21.5).contains(&xf) && (26.0..=27.6).contains(&yf);

                if in_stem || in_head || in_base {
                    r = 255;
                    g = 255;
                    b = 255;
                }

                rgba[idx] = r;
                rgba[idx + 1] = g;
                rgba[idx + 2] = b;
                rgba[idx + 3] = a;
            }
        }
    }

    (rgba, W as u32, H as u32)
}

fn build_purrdl_rgba_icon() -> Icon {
    let (rgba, w, h) = purrdl_icon_rgba();
    Icon::from_rgba(rgba, w, h).expect("valid 32x32 RGBA icon")
}

fn in_rounded_rect(x: f32, y: f32, left: f32, top: f32, w: f32, h: f32, r: f32) -> bool {
    let right = left + w;
    let bottom = top + h;
    if x < left || x > right || y < top || y > bottom {
        return false;
    }
    let cx = if x < left + r {
        left + r
    } else if x > right - r {
        right - r
    } else {
        x
    };
    let cy = if y < top + r {
        top + r
    } else if y > bottom - r {
        bottom - r
    } else {
        y
    };
    let dx = x - cx;
    let dy = y - cy;
    dx * dx + dy * dy <= r * r
}

fn point_in_triangle(px: f32, py: f32, a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> bool {
    let sign = |p1: (f32, f32), p2: (f32, f32), p3: (f32, f32)| {
        (p1.0 - p3.0) * (p2.1 - p3.1) - (p2.0 - p3.0) * (p1.1 - p3.1)
    };
    let d1 = sign((px, py), a, b);
    let d2 = sign((px, py), b, c);
    let d3 = sign((px, py), c, a);
    let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(has_neg && has_pos)
}
