//! Native Windows 10/11 system notifications via `Shell_NotifyIconW(NIF_INFO)`.
//!
//! Uses the existing headless daemon tray icon so notifications work even when the
//! on-demand `--ui` process has exited, without writing `.lnk` files to the Start Menu.
//! Clicking a notification is captured via `SetWindowSubclass` on the tray HWND
//! (`NIN_BALLOONUSERCLICK`) to open the download folder or wake up the main window.

use crate::tray::TrayCommand;
#[cfg(any(windows, test))]
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum NotifyClickAction {
    #[default]
    None,
    OpenDownloadDir {
        path: PathBuf,
    },
    ShowWindow,
}

type WakeHook = (
    async_channel::Sender<TrayCommand>,
    Arc<dyn Fn() + Send + Sync>,
);

#[cfg(any(windows, test))]
#[derive(Default)]
struct NotificationActionTracker {
    active: Option<NotifyClickAction>,
    pending: VecDeque<NotifyClickAction>,
}

#[cfg(any(windows, test))]
impl NotificationActionTracker {
    fn enqueue(&mut self, action: NotifyClickAction) {
        self.pending.push_back(action);
    }

    fn send_failed(&mut self) {
        self.pending.pop_back();
    }

    fn shown(&mut self) {
        if let Some(next) = self.pending.pop_front() {
            self.active = Some(next);
        }
    }

    fn expired(&mut self) {
        // A late HIDE can race a replacement. Only SHOW may consume the queue.
        if self.pending.is_empty() {
            self.active = None;
        }
    }

    fn clicked(&mut self) -> Option<NotifyClickAction> {
        self.active.take()
    }
}

#[cfg(windows)]
static ACTIONS: std::sync::LazyLock<std::sync::Mutex<NotificationActionTracker>> =
    std::sync::LazyLock::new(Default::default);
static WAKE_HOOK: OnceLock<WakeHook> = OnceLock::new();

pub fn install_click_handler(
    cmd_tx: async_channel::Sender<TrayCommand>,
    wake_loop: Arc<dyn Fn() + Send + Sync>,
) {
    let _ = WAKE_HOOK.set((cmd_tx, wake_loop));
    #[cfg(windows)]
    ensure_tray_subclass_installed();
}

pub fn format_complete_notification(filename: &str, size_text: &str) -> (String, String) {
    let body = if size_text.is_empty() || size_text == "未知" {
        format!("{filename} 已保存\n点击打开所在目录")
    } else {
        format!("{filename}（{size_text}）\n点击打开所在目录")
    };
    ("下载完成 · PurrDL".to_string(), body)
}

pub fn format_skipped_notification(filename: &str, size_text: &str) -> (String, String) {
    let body = if size_text.is_empty() {
        format!("{filename} 已存在，已跳过\n点击打开所在目录")
    } else {
        format!("{filename}（{size_text}）已存在，已跳过\n点击打开所在目录")
    };
    ("文件已存在 · PurrDL".to_string(), body)
}

pub fn format_rpc_push_notification(filename: &str) -> (String, String) {
    (
        "收到远程下载推送 · PurrDL".to_string(),
        format!("{filename} 已加入下载队列\n点击查看下载进度"),
    )
}

pub fn format_error_notification(filename: &str, error: &str) -> (String, String) {
    (
        "下载失败 · PurrDL".to_string(),
        format!("{filename}\n{error}"),
    )
}

#[cfg(windows)]
pub fn show_notification(title: &str, body: &str, is_error: bool, click_action: NotifyClickAction) {
    // Shell_NotifyIconW may re-enter our window procedure. Do not hold the lock across it.
    if let Ok(mut tracker) = ACTIONS.lock() {
        tracker.enqueue(click_action);
    }
    if !show_tray_notification(title, body, is_error)
        && let Ok(mut tracker) = ACTIONS.lock()
    {
        tracker.send_failed();
    }
}

#[cfg(windows)]
fn dispatch_balloon_click(action: NotifyClickAction) {
    match action {
        NotifyClickAction::OpenDownloadDir { path } => open_download_location(&path),
        NotifyClickAction::ShowWindow => {
            if let Some((tx, wake)) = WAKE_HOOK.get() {
                let _ = tx.try_send(TrayCommand::ShowWindow);
                wake();
            }
        }
        NotifyClickAction::None => {}
    }
}

#[cfg(windows)]
fn open_download_location(path: &std::path::Path) {
    crate::win32_window::reveal_path_in_explorer(path);
}

#[cfg(windows)]
fn ensure_tray_subclass_installed() {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};

    const WM_USER_TRAYICON: u32 = 6002;
    const NIN_BALLOONSHOW: u32 = 0x0402;
    const NIN_BALLOONHIDE: u32 = 0x0403;
    const NIN_BALLOONTIMEOUT: u32 = 0x0404;
    const NIN_BALLOONUSERCLICK: u32 = 0x0405;
    const PURRDL_NOTIFY_SUBCLASS_ID: usize = 0x5055_5252;

    static INSTALLED: AtomicBool = AtomicBool::new(false);

    #[link(name = "comctl32")]
    unsafe extern "system" {
        fn SetWindowSubclass(
            hwnd: *mut c_void,
            pfn_subclass: unsafe extern "system" fn(
                *mut c_void,
                u32,
                usize,
                isize,
                usize,
                usize,
            ) -> isize,
            u_id_subclass: usize,
            dw_ref_data: usize,
        ) -> i32;
        fn DefSubclassProc(hwnd: *mut c_void, u_msg: u32, w_param: usize, l_param: isize) -> isize;
    }

    unsafe extern "system" fn notify_subclass_proc(
        hwnd: *mut c_void,
        u_msg: u32,
        w_param: usize,
        l_param: isize,
        _u_id_subclass: usize,
        _dw_ref_data: usize,
    ) -> isize {
        if u_msg == WM_USER_TRAYICON {
            let event = l_param as u32 & 0xFFFF;
            if (NIN_BALLOONSHOW..=NIN_BALLOONUSERCLICK).contains(&event)
                && let Ok(mut tracker) = ACTIONS.lock()
            {
                match event {
                    NIN_BALLOONSHOW => tracker.shown(),
                    NIN_BALLOONHIDE | NIN_BALLOONTIMEOUT => tracker.expired(),
                    NIN_BALLOONUSERCLICK => {
                        let action = tracker.clicked();
                        drop(tracker);
                        if let Some(action) = action {
                            dispatch_balloon_click(action);
                        }
                    }
                    _ => unreachable!(),
                }
                return 0;
            }
        }
        unsafe { DefSubclassProc(hwnd, u_msg, w_param, l_param) }
    }

    if INSTALLED.load(Ordering::Acquire) {
        return;
    }
    let hwnd = find_tray_icon_hwnd();
    if hwnd.is_null() {
        return;
    }
    let ok = unsafe { SetWindowSubclass(hwnd, notify_subclass_proc, PURRDL_NOTIFY_SUBCLASS_ID, 0) };
    if ok != 0 {
        INSTALLED.store(true, Ordering::Release);
    }
}

#[cfg(windows)]
fn show_tray_notification(title: &str, body: &str, is_error: bool) -> bool {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicU32, Ordering};

    const NIM_MODIFY: u32 = 0x0000_0001;
    const NIF_INFO: u32 = 0x0000_0010;
    const NIIF_INFO: u32 = 0x0000_0001;
    const NIIF_ERROR: u32 = 0x0000_0003;
    const NIIF_USER: u32 = 0x0000_0004;
    const NIIF_LARGE_ICON: u32 = 0x0000_0020;
    const S_OK: i32 = 0;

    static CACHED_TRAY_UID: AtomicU32 = AtomicU32::new(0);

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    #[repr(C)]
    #[derive(Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct NotifyIconIdentifier {
        cb_size: u32,
        hwnd: *mut c_void,
        u_id: u32,
        guid_item: Guid,
    }

    #[repr(C)]
    struct NotifyIconDataW {
        cb_size: u32,
        hwnd: *mut c_void,
        u_id: u32,
        u_flags: u32,
        u_callback_message: u32,
        h_icon: *mut c_void,
        sz_tip: [u16; 128],
        dw_state: u32,
        dw_state_mask: u32,
        sz_info: [u16; 256],
        u_timeout_or_version: u32,
        sz_info_title: [u16; 64],
        dw_info_flags: u32,
        guid_item: Guid,
        h_balloon_icon: *mut c_void,
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn Shell_NotifyIconW(dw_message: u32, lp_data: *const NotifyIconDataW) -> i32;
        fn Shell_NotifyIconGetRect(
            identifier: *const NotifyIconIdentifier,
            icon_location: *mut Rect,
        ) -> i32;
    }

    ensure_tray_subclass_installed();

    let hwnd = find_tray_icon_hwnd();
    if hwnd.is_null() {
        tracing::debug!("tray icon window not found; skipping system notification");
        return false;
    }

    // Discover the actual `uID` assigned by `tray-icon` (typically 2, since `TrayIconBuilder::new`
    // consumes 1 for `TrayIconId::new_unique` and `TrayIcon::new` consumes 2 for `internal_id`).
    let discover_uid = || -> Option<u32> {
        for candidate in [2u32, 1, 3, 4, 5, 6, 7, 8] {
            let ident = NotifyIconIdentifier {
                cb_size: std::mem::size_of::<NotifyIconIdentifier>() as u32,
                hwnd,
                u_id: candidate,
                guid_item: Guid::default(),
            };
            let mut rect = Rect::default();
            if unsafe { Shell_NotifyIconGetRect(&ident, &mut rect) } == S_OK {
                return Some(candidate);
            }
        }
        None
    };

    let mut sz_info_title = [0u16; 64];
    write_wide_truncated(title, &mut sz_info_title);

    let mut sz_info = [0u16; 256];
    write_wide_truncated(body, &mut sz_info);

    let h_balloon_icon = crate::win32_window::cached_hicon();
    let primary_flags = if is_error {
        NIIF_ERROR | NIIF_LARGE_ICON
    } else if !h_balloon_icon.is_null() {
        NIIF_USER | NIIF_LARGE_ICON
    } else {
        NIIF_INFO
    };

    let try_send = |uid: u32, dw_info_flags: u32, icon: *mut c_void| -> bool {
        let nid = NotifyIconDataW {
            cb_size: std::mem::size_of::<NotifyIconDataW>() as u32,
            hwnd,
            u_id: uid,
            u_flags: NIF_INFO,
            u_callback_message: 0,
            h_icon: std::ptr::null_mut(),
            sz_tip: [0; 128],
            dw_state: 0,
            dw_state_mask: 0,
            sz_info,
            u_timeout_or_version: 0,
            sz_info_title,
            dw_info_flags,
            guid_item: Guid::default(),
            h_balloon_icon: icon,
        };
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) != 0 }
    };

    let cached = CACHED_TRAY_UID.load(Ordering::Relaxed);
    let uid = if cached != 0 {
        cached
    } else if let Some(found) = discover_uid() {
        CACHED_TRAY_UID.store(found, Ordering::Relaxed);
        found
    } else {
        2
    };

    if try_send(uid, primary_flags, h_balloon_icon) {
        return true;
    }

    // Retry with standard system info/error icon or re-probe candidate uIDs if tray icon ID changed.
    let fallback_flags = if is_error { NIIF_ERROR } else { NIIF_INFO };
    if try_send(uid, fallback_flags, std::ptr::null_mut()) {
        return true;
    }

    for candidate in [2u32, 1, 3, 4, 5, 6, 7, 8] {
        if candidate == uid {
            continue;
        }
        if try_send(candidate, primary_flags, h_balloon_icon)
            || try_send(candidate, fallback_flags, std::ptr::null_mut())
        {
            CACHED_TRAY_UID.store(candidate, Ordering::Relaxed);
            return true;
        }
    }

    let os_err = std::io::Error::last_os_error();
    tracing::warn!(uid, "Shell_NotifyIconW(NIF_INFO) failed: {os_err}");
    false
}

#[cfg(windows)]
fn find_tray_icon_hwnd() -> *mut std::ffi::c_void {
    use std::ffi::c_void;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn FindWindowExW(
            hwnd_parent: *mut c_void,
            hwnd_child_after: *mut c_void,
            lpsz_class: *const u16,
            lpsz_window: *const u16,
        ) -> *mut c_void;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, lpdw_process_id: *mut u32) -> u32;
    }

    let class_name: Vec<u16> = "tray_icon_app"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let my_pid = std::process::id();
    let mut current: *mut c_void = std::ptr::null_mut();

    loop {
        current = unsafe {
            FindWindowExW(
                std::ptr::null_mut(),
                current,
                class_name.as_ptr(),
                std::ptr::null(),
            )
        };
        if current.is_null() {
            return std::ptr::null_mut();
        }
        let mut pid: u32 = 0;
        unsafe { GetWindowThreadProcessId(current, &mut pid) };
        if pid == my_pid {
            return current;
        }
    }
}

#[cfg(windows)]
fn write_wide_truncated(text: &str, buf: &mut [u16]) {
    if buf.is_empty() {
        return;
    }
    let max_units = buf.len() - 1;
    let mut written = 0usize;
    for ch in text.chars() {
        let mut tmp = [0u16; 2];
        let encoded = ch.encode_utf16(&mut tmp);
        if written + encoded.len() > max_units {
            break;
        }
        for &u in encoded.iter() {
            buf[written] = u;
            written += 1;
        }
    }
    buf[written] = 0;
}

#[cfg(not(windows))]
pub fn show_notification(_: &str, _: &str, _: bool, _: NotifyClickAction) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn download(name: &str) -> NotifyClickAction {
        NotifyClickAction::OpenDownloadDir { path: name.into() }
    }

    #[test]
    fn clicks_follow_visible_balloons_not_the_latest_enqueue() {
        let mut queue = NotificationActionTracker::default();
        queue.enqueue(download("a"));
        queue.shown();
        queue.enqueue(download("b"));
        queue.enqueue(NotifyClickAction::ShowWindow);
        assert_eq!(queue.clicked(), Some(download("a")));
        assert_eq!(queue.clicked(), None);
        queue.expired();
        queue.shown();
        assert_eq!(queue.clicked(), Some(download("b")));
        queue.shown();
        assert_eq!(queue.clicked(), Some(NotifyClickAction::ShowWindow));
    }

    #[test]
    fn replacement_waits_for_show_and_empty_queue_expires() {
        let mut queue = NotificationActionTracker::default();
        queue.enqueue(download("first"));
        queue.shown();
        queue.enqueue(download("next"));
        queue.expired();
        assert_eq!(queue.active, Some(download("first")));
        queue.shown();
        queue.shown();
        assert_eq!(queue.active, Some(download("next")));
        queue.expired();
        assert_eq!(queue.clicked(), None);
    }

    #[test]
    fn failed_sends_and_noop_balloons_do_not_shift_other_clicks() {
        let mut queue = NotificationActionTracker::default();
        queue.enqueue(NotifyClickAction::None);
        queue.enqueue(download("failed"));
        queue.send_failed();
        queue.enqueue(download("visible"));
        assert_eq!(queue.clicked(), None);
        queue.shown();
        assert_eq!(queue.clicked(), Some(NotifyClickAction::None));
        queue.shown();
        assert_eq!(queue.clicked(), Some(download("visible")));
    }
}
