mod com;

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

const SW_HIDE: i32 = 0;
const SW_SHOWNORMAL: i32 = 1;
const SW_SHOWMAXIMIZED: i32 = 3;
const HWND_TOPMOST: *mut c_void = (-1isize) as *mut c_void;
const HWND_NOTOPMOST: *mut c_void = (-2isize) as *mut c_void;
const SWP_NOMOVE: u32 = 0x0002;
const SWP_NOSIZE: u32 = 0x0001;
const SWP_SHOWWINDOW: u32 = 0x0040;
const WM_SETICON: u32 = 0x0080;
const ICON_SMALL: usize = 0;
const ICON_BIG: usize = 1;
const BI_RGB: u32 = 0;
const DIB_RGB_COLORS: u32 = 0;

static CACHED_HWND: AtomicUsize = AtomicUsize::new(0);
static SMALL_HICON: OnceLock<usize> = OnceLock::new();
static BIG_HICON: OnceLock<usize> = OnceLock::new();

#[repr(C)]
struct BitmapInfoHeader {
    bi_size: u32,
    bi_width: i32,
    bi_height: i32,
    bi_planes: u16,
    bi_bit_count: u16,
    bi_compression: u32,
    bi_size_image: u32,
    bi_x_pels_per_meter: i32,
    bi_y_pels_per_meter: i32,
    bi_clr_used: u32,
    bi_clr_important: u32,
}

#[repr(C)]
struct IconInfo {
    f_icon: i32,
    x_hotspot: u32,
    y_hotspot: u32,
    hbm_mask: *mut c_void,
    hbm_color: *mut c_void,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn EnumWindows(
        lp_enum_func: unsafe extern "system" fn(*mut c_void, isize) -> i32,
        l_param: isize,
    ) -> i32;
    fn IsWindow(hwnd: *mut c_void) -> i32;
    fn GetWindowThreadProcessId(hwnd: *mut c_void, lpdw_process_id: *mut u32) -> u32;
    fn GetWindowTextW(hwnd: *mut c_void, lp_string: *mut u16, n_max_count: i32) -> i32;
    fn ShowWindow(hwnd: *mut c_void, n_cmd_show: i32) -> i32;
    fn IsZoomed(hwnd: *mut c_void) -> i32;
    fn GetWindowPlacement(hwnd: *mut c_void, placement: *mut WindowPlacement) -> i32;
    fn SetWindowPlacement(hwnd: *mut c_void, placement: *const WindowPlacement) -> i32;
    fn MonitorFromRect(rect: *const Rect, flags: u32) -> *mut c_void;
    fn SetWindowPos(
        hwnd: *mut c_void,
        hwnd_insert_after: *mut c_void,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        u_flags: u32,
    ) -> i32;
    fn BringWindowToTop(hwnd: *mut c_void) -> i32;
    fn SetForegroundWindow(hwnd: *mut c_void) -> i32;
    fn SendMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn CreateIconIndirect(piconinfo: *const IconInfo) -> *mut c_void;
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateDIBSection(
        hdc: *mut c_void,
        pbmi: *const BitmapInfoHeader,
        usage: u32,
        ppv_bits: *mut *mut c_void,
        h_section: *mut c_void,
        offset: u32,
    ) -> *mut c_void;
    fn CreateBitmap(
        n_width: i32,
        n_height: i32,
        n_planes: u32,
        n_bit_count: u32,
        lp_bits: *const c_void,
    ) -> *mut c_void;
    fn DeleteObject(ho: *mut c_void) -> i32;
}

pub fn cached_hicon() -> *mut c_void {
    *SMALL_HICON.get_or_init(|| create_purrdl_hicon(32) as usize) as *mut c_void
}

fn big_hicon() -> *mut c_void {
    *BIG_HICON.get_or_init(|| create_purrdl_hicon(64) as usize) as *mut c_void
}

fn create_purrdl_hicon(size: u32) -> *mut c_void {
    let (rgba, w, h) = crate::tray::purrdl_icon_rgba_sized(size);
    let bmi = BitmapInfoHeader {
        bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
        bi_width: w as i32,
        bi_height: -(h as i32), // top-down DIB
        bi_planes: 1,
        bi_bit_count: 32,
        bi_compression: BI_RGB,
        bi_size_image: 0,
        bi_x_pels_per_meter: 0,
        bi_y_pels_per_meter: 0,
        bi_clr_used: 0,
        bi_clr_important: 0,
    };
    let mut bits_ptr: *mut c_void = std::ptr::null_mut();
    unsafe {
        let hbm_color = CreateDIBSection(
            std::ptr::null_mut(),
            &bmi,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            std::ptr::null_mut(),
            0,
        );
        if hbm_color.is_null() {
            return std::ptr::null_mut();
        }
        if bits_ptr.is_null() {
            DeleteObject(hbm_color);
            return std::ptr::null_mut();
        }
        let bgra = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, (w * h * 4) as usize);
        for (dst, src) in bgra
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(rgba.as_chunks::<4>().0.iter())
        {
            // DrawIconEx blends a 32-bit color bitmap as premultiplied BGRA.
            let [r, g, b, a] = *src;
            let channel = |c: u8| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
            *dst = [channel(b), channel(g), channel(r), a];
        }
        let hbm_mask = CreateBitmap(w as i32, h as i32, 1, 1, std::ptr::null());
        if hbm_mask.is_null() {
            DeleteObject(hbm_color);
            return std::ptr::null_mut();
        }
        let info = IconInfo {
            f_icon: 1,
            x_hotspot: 0,
            y_hotspot: 0,
            hbm_mask,
            hbm_color,
        };
        let hicon = CreateIconIndirect(&info);
        DeleteObject(hbm_color);
        DeleteObject(hbm_mask);
        hicon
    }
}

fn find_purrdl_hwnd() -> *mut c_void {
    let cached = CACHED_HWND.load(Ordering::Relaxed) as *mut c_void;
    if !cached.is_null() && unsafe { IsWindow(cached) != 0 } {
        return cached;
    }

    struct SearchCtx {
        pid: u32,
        found: *mut c_void,
    }

    unsafe extern "system" fn enum_proc(hwnd: *mut c_void, lparam: isize) -> i32 {
        let ctx = unsafe { &mut *(lparam as *mut SearchCtx) };
        let mut win_pid: u32 = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut win_pid) };
        if win_pid == ctx.pid {
            let mut buf = [0u16; 64];
            let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
            if len > 0 && String::from_utf16_lossy(&buf[..len as usize]) == "PurrDL" {
                ctx.found = hwnd;
                return 0;
            }
        }
        1
    }

    let mut ctx = SearchCtx {
        pid: std::process::id(),
        found: std::ptr::null_mut(),
    };
    unsafe {
        EnumWindows(enum_proc, (&mut ctx as *mut SearchCtx) as isize);
    }
    if !ctx.found.is_null() {
        CACHED_HWND.store(ctx.found as usize, Ordering::Relaxed);
    }
    ctx.found
}

pub fn hide_purrdl_window() -> bool {
    let hwnd = find_purrdl_hwnd();
    if hwnd.is_null() {
        return false;
    }
    unsafe {
        ShowWindow(hwnd, SW_HIDE);
    }
    true
}

pub fn bring_purrdl_window_to_front() {
    let hwnd = find_purrdl_hwnd();
    if hwnd.is_null() {
        return;
    }
    unsafe {
        for (kind, icon) in [(ICON_SMALL, cached_hicon()), (ICON_BIG, big_hicon())] {
            if !icon.is_null() {
                SendMessageW(hwnd, WM_SETICON, kind, icon as isize);
            }
        }
        ShowWindow(
            hwnd,
            if IsZoomed(hwnd) != 0 {
                SW_SHOWMAXIMIZED
            } else {
                SW_SHOWNORMAL
            },
        );
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW;
        SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags);
        SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, flags);
        BringWindowToTop(hwnd);
        SetForegroundWindow(hwnd);
    }
}

/// Opens the native Win32 file dialog to pick a local `.torrent` file.
pub fn pick_torrent_file() -> Option<std::path::PathBuf> {
    const OFN_PATHMUSTEXIST: u32 = 0x0000_0800;
    const OFN_FILEMUSTEXIST: u32 = 0x0000_1000;
    const OFN_NOCHANGEDIR: u32 = 0x0000_0008;

    #[repr(C)]
    struct OpenFileNameW {
        l_struct_size: u32,
        hwnd_owner: *mut c_void,
        h_instance: *mut c_void,
        lpstr_filter: *const u16,
        lpstr_custom_filter: *mut u16,
        n_max_cust_filter: u32,
        n_filter_index: u32,
        lpstr_file: *mut u16,
        n_max_file: u32,
        lpstr_file_title: *mut u16,
        n_max_file_title: u32,
        lpstr_initial_dir: *const u16,
        lpstr_title: *const u16,
        flags: u32,
        n_file_offset: u16,
        n_file_extension: u16,
        lpstr_def_ext: *const u16,
        l_cust_data: isize,
        lpfn_hook: *const c_void,
        lp_template_name: *const u16,
        pv_reserved: *mut c_void,
        dw_reserved: u32,
        flags_ex: u32,
    }

    #[link(name = "comdlg32")]
    unsafe extern "system" {
        fn GetOpenFileNameW(lpofn: *mut OpenFileNameW) -> i32;
    }

    let filter: Vec<u16> = "BitTorrent 种子文件 (*.torrent)\0*.torrent\0所有文件 (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let title: Vec<u16> = "选择 .torrent 种子文件\0".encode_utf16().collect();
    let mut file_buf = vec![0u16; 32_768];

    let mut ofn = OpenFileNameW {
        l_struct_size: std::mem::size_of::<OpenFileNameW>() as u32,
        hwnd_owner: find_purrdl_hwnd(),
        h_instance: std::ptr::null_mut(),
        lpstr_filter: filter.as_ptr(),
        lpstr_custom_filter: std::ptr::null_mut(),
        n_max_cust_filter: 0,
        n_filter_index: 1,
        lpstr_file: file_buf.as_mut_ptr(),
        n_max_file: file_buf.len() as u32,
        lpstr_file_title: std::ptr::null_mut(),
        n_max_file_title: 0,
        lpstr_initial_dir: std::ptr::null(),
        lpstr_title: title.as_ptr(),
        flags: OFN_PATHMUSTEXIST | OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR,
        n_file_offset: 0,
        n_file_extension: 0,
        lpstr_def_ext: std::ptr::null(),
        l_cust_data: 0,
        lpfn_hook: std::ptr::null(),
        lp_template_name: std::ptr::null(),
        pv_reserved: std::ptr::null_mut(),
        dw_reserved: 0,
        flags_ex: 0,
    };

    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
    if ok == 0 {
        return None;
    }
    let len = file_buf.iter().position(|&c| c == 0).unwrap_or(0);
    if len == 0 {
        return None;
    }
    use std::os::windows::ffi::OsStringExt;
    let os_str = std::ffi::OsString::from_wide(&file_buf[..len]);
    Some(std::path::PathBuf::from(os_str))
}

pub fn pick_folder(initial_dir: Option<&Path>) -> Option<PathBuf> {
    com::pick_folder(find_purrdl_hwnd(), initial_dir)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum TaskbarProgressState {
    NoProgress = 0,
    Indeterminate = 1,
    Normal = 2,
}
pub fn set_taskbar_progress(state: TaskbarProgressState, completed: u64, total: u64) {
    let hwnd = find_purrdl_hwnd();
    if !hwnd.is_null() {
        com::set_taskbar_progress(hwnd, state, completed, total);
    }
}

pub fn detect_system_dark_mode() -> bool {
    const HKCU: *mut c_void = 0x8000_0001u32 as i32 as isize as *mut c_void;
    const RRF_RT_REG_DWORD: u32 = 0x10;
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegGetValueW(
            key: *mut c_void,
            subkey: *const u16,
            name: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut c_void,
            len: *mut u32,
        ) -> i32;
    }
    let key: Vec<_> = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"
        .encode_utf16()
        .chain([0])
        .collect();
    let value: Vec<_> = "AppsUseLightTheme\0".encode_utf16().collect();
    let mut light = 0u32;
    let mut bytes = size_of::<u32>() as u32;
    let result = unsafe {
        RegGetValueW(
            HKCU,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            std::ptr::addr_of_mut!(light).cast(),
            &mut bytes,
        )
    };
    result != 0 || light == 0
}

use purrdl_core::WindowBoundsConfig as Win32Placement;

#[repr(C)]
#[derive(Default)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
#[derive(Default)]
struct WindowPlacement {
    length: u32,
    flags: u32,
    show_cmd: u32,
    min_position: [i32; 2],
    max_position: [i32; 2],
    normal: Rect,
}

fn native_placement(hwnd: *mut c_void) -> Option<WindowPlacement> {
    let mut placement = WindowPlacement {
        length: size_of::<WindowPlacement>() as u32,
        ..Default::default()
    };
    if hwnd.is_null() || unsafe { GetWindowPlacement(hwnd, &mut placement) } == 0 {
        return None;
    }
    Some(placement)
}

pub fn get_purrdl_window_placement() -> Option<Win32Placement> {
    const WPF_RESTORETOMAXIMIZED: u32 = 2;
    let hwnd = find_purrdl_hwnd();
    let placement = native_placement(hwnd)?;
    let rect = placement.normal;
    Some(Win32Placement {
        x: rect.left,
        y: rect.top,
        width: rect.right.checked_sub(rect.left)?.try_into().ok()?,
        height: rect.bottom.checked_sub(rect.top)?.try_into().ok()?,
        maximized: placement.show_cmd == SW_SHOWMAXIMIZED as u32
            || placement.flags & WPF_RESTORETOMAXIMIZED != 0
            || unsafe { IsZoomed(hwnd) != 0 },
    })
}

fn placement_rect(p: &Win32Placement) -> Option<Rect> {
    Some(Rect {
        left: p.x,
        top: p.y,
        right: p.x.checked_add(p.width.max(820).try_into().ok()?)?,
        bottom: p.y.checked_add(p.height.max(540).try_into().ok()?)?,
    })
}

pub fn placement_on_screen(p: &Win32Placement) -> bool {
    const MONITOR_DEFAULTTONULL: u32 = 0;
    placement_rect(p)
        .is_some_and(|rect| !unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONULL) }.is_null())
}

pub fn apply_purrdl_window_placement(p: &Win32Placement) -> bool {
    let hwnd = find_purrdl_hwnd();
    let Some(mut placement) = native_placement(hwnd) else {
        return false;
    };
    // Use SetWindowPlacement, not SetWindowPos: rcNormalPosition is in workspace
    // coordinates. Mixing them causes drift when the taskbar is at the top/left.
    // A disconnected monitor falls back to GPUI's centered position, but
    // still restores maximization.
    if placement_on_screen(p)
        && let Some(rect) = placement_rect(p)
    {
        placement.normal = rect;
    }
    placement.show_cmd = if p.maximized {
        SW_SHOWMAXIMIZED
    } else {
        SW_SHOWNORMAL
    } as u32;
    placement.flags = 0;
    unsafe { SetWindowPlacement(hwnd, &placement) != 0 }
}

pub fn reveal_path_in_explorer(path: &Path) {
    use std::os::windows::process::CommandExt;
    let Ok(path) = std::path::absolute(path) else {
        return;
    };
    if path.exists() {
        let mut select = std::ffi::OsString::from("/select,\"");
        select.push(&path);
        select.push("\"");
        if std::process::Command::new("explorer.exe")
            .raw_arg(select)
            .spawn()
            .is_ok()
        {
            return;
        }
    }
    if let Some(parent) = path.ancestors().skip(1).find(|p| p.is_dir()) {
        let _ = open::that(parent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_keeps_negative_origins_and_checks_bounds() {
        let p = Win32Placement {
            x: -1920,
            y: -100,
            width: 1,
            height: 0,
            maximized: true,
        };
        let rect = placement_rect(&p).unwrap();
        assert_eq!(
            (rect.left, rect.top, rect.right, rect.bottom),
            (-1920, -100, -1100, 440)
        );
        assert!(placement_rect(&Win32Placement { x: i32::MAX, ..p }).is_none());
        assert!(
            placement_rect(&Win32Placement {
                height: u32::MAX,
                ..p
            })
            .is_none()
        );
    }
}
