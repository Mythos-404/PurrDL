//! Small, apartment-local COM bindings for the shell APIs used by PurrDL.

use super::TaskbarProgressState;
use std::ffi::{OsString, c_void};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::{NonNull, null_mut};

type Ptr = *mut c_void;

#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

const fn guid(value: u128) -> Guid {
    Guid(
        (value >> 96) as u32,
        (value >> 80) as u16,
        (value >> 64) as u16,
        (value as u64).to_be_bytes(),
    )
}

const CLSID_FILE_OPEN_DIALOG: Guid = guid(0xdc1c5a9c_e88a_4dde_a5a1_60f82a20aef7);
const IID_FILE_OPEN_DIALOG: Guid = guid(0xd57c7288_d4ad_4768_be02_9d969532d960);
const IID_SHELL_ITEM: Guid = guid(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);
const CLSID_TASKBAR_LIST: Guid = guid(0x56fdf344_fd6d_11d0_958a_006097c9a090);
const IID_TASKBAR_LIST3: Guid = guid(0xea1afb91_9e28_4b86_90e9_9e9f8a5eefaf);

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: Ptr, flags: u32) -> i32;
    fn CoUninitialize();
    fn CoCreateInstance(
        class: *const Guid,
        outer: Ptr,
        context: u32,
        iid: *const Guid,
        out: *mut Ptr,
    ) -> i32;
    fn CoTaskMemFree(mem: Ptr);
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn SHCreateItemFromParsingName(
        path: *const u16,
        bind_ctx: Ptr,
        iid: *const Guid,
        out: *mut Ptr,
    ) -> i32;
}

struct Apartment;

impl Apartment {
    fn enter() -> Result<Self, i32> {
        const COINIT_APARTMENTTHREADED: u32 = 2;
        match unsafe { CoInitializeEx(null_mut(), COINIT_APARTMENTTHREADED) } {
            hr if hr >= 0 => Ok(Self), // Both S_OK and S_FALSE need CoUninitialize.
            hr => Err(hr),
        }
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

// Only the prefixes we use. All three interfaces inherit IUnknown at slot zero.
#[repr(C)]
struct Unknown {
    _query_and_add_ref: [usize; 2],
    release: unsafe extern "system" fn(Ptr) -> u32,
}

#[repr(C)]
struct FileDialog {
    _base: Unknown,
    show: unsafe extern "system" fn(Ptr, Ptr) -> i32,
    _slots_4_8: [usize; 5],
    set_options: unsafe extern "system" fn(Ptr, u32) -> i32,
    _slots_10_11: [usize; 2],
    set_folder: unsafe extern "system" fn(Ptr, Ptr) -> i32,
    _slots_13_19: [usize; 7],
    get_result: unsafe extern "system" fn(Ptr, *mut Ptr) -> i32,
}

#[repr(C)]
struct ShellItem {
    _base: Unknown,
    _bind_and_get_parent: [usize; 2],
    get_display_name: unsafe extern "system" fn(Ptr, u32, *mut *mut u16) -> i32,
}

#[repr(C)]
struct TaskbarList3 {
    _base: Unknown,
    hr_init: unsafe extern "system" fn(Ptr) -> i32,
    _slots_4_8: [usize; 5],
    set_value: unsafe extern "system" fn(Ptr, Ptr, u64, u64) -> i32,
    set_state: unsafe extern "system" fn(Ptr, Ptr, TaskbarProgressState) -> i32,
}

struct Interface<V>(NonNull<*const V>);

impl<V> Interface<V> {
    // The caller must supply the IID corresponding to V and transfer one owned reference.
    unsafe fn from_out(call: impl FnOnce(*mut Ptr) -> i32) -> Option<Self> {
        let mut ptr = null_mut();
        if call(&mut ptr) < 0 {
            return None;
        }
        NonNull::new(ptr.cast()).map(Self)
    }

    fn raw(&self) -> Ptr {
        self.0.as_ptr().cast()
    }

    fn table(&self) -> &V {
        unsafe { &**self.0.as_ptr() }
    }
}

impl<V> Drop for Interface<V> {
    fn drop(&mut self) {
        unsafe {
            let base = &*(*self.0.as_ptr()).cast::<Unknown>();
            (base.release)(self.raw());
        }
    }
}

const CLSCTX_INPROC_SERVER: u32 = 1;
const RPC_E_CHANGED_MODE: i32 = 0x80010106u32 as i32;

pub(super) fn pick_folder(owner: Ptr, initial_dir: Option<&Path>) -> Option<PathBuf> {
    let _sta = match Apartment::enter() {
        Ok(sta) => sta,
        // Never uninitialize another component's MTA. Use a fresh STA without an
        // owner on the blocked calling thread, avoiding cross-thread modal messages.
        Err(RPC_E_CHANGED_MODE) => {
            let initial = initial_dir.map(Path::to_owned);
            return std::thread::Builder::new()
                .spawn(move || {
                    let _sta = Apartment::enter().ok()?;
                    folder_dialog(null_mut(), initial.as_deref())
                })
                .ok()?
                .join()
                .ok()?;
        }
        Err(_) => return None,
    };
    folder_dialog(owner, initial_dir)
}

fn folder_dialog(owner: Ptr, initial_dir: Option<&Path>) -> Option<PathBuf> {
    const FOS_NOCHANGEDIR: u32 = 0x8;
    const FOS_PICKFOLDERS: u32 = 0x20;
    const FOS_FORCEFILESYSTEM: u32 = 0x40;
    const FOS_PATHMUSTEXIST: u32 = 0x800;
    const SIGDN_FILESYSPATH: u32 = 0x80058000;
    unsafe {
        let dialog = Interface::<FileDialog>::from_out(|out| {
            CoCreateInstance(
                &CLSID_FILE_OPEN_DIALOG,
                null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_FILE_OPEN_DIALOG,
                out,
            )
        })?;
        let v = dialog.table();
        let options = FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_NOCHANGEDIR;
        if (v.set_options)(dialog.raw(), options) < 0 {
            return None;
        }
        if let Some(dir) = initial_dir {
            let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
            if let Some(item) = Interface::<ShellItem>::from_out(|out| {
                SHCreateItemFromParsingName(wide.as_ptr(), null_mut(), &IID_SHELL_ITEM, out)
            }) {
                (v.set_folder)(dialog.raw(), item.raw());
            }
        }
        if (v.show)(dialog.raw(), owner) < 0 {
            return None; // Includes user cancellation.
        }
        let item = Interface::<ShellItem>::from_out(|out| (v.get_result)(dialog.raw(), out))?;
        let mut name = null_mut();
        if (item.table().get_display_name)(item.raw(), SIGDN_FILESYSPATH, &mut name) < 0
            || name.is_null()
        {
            return None;
        }
        let mut len = 0;
        while *name.add(len) != 0 {
            len += 1;
        }
        let path = OsString::from_wide(std::slice::from_raw_parts(name, len));
        CoTaskMemFree(name.cast());
        Some(path.into())
    }
}

pub(super) fn set_taskbar_progress(
    hwnd: Ptr,
    state: TaskbarProgressState,
    completed: u64,
    total: u64,
) {
    let _sta = match Apartment::enter() {
        Ok(sta) => Some(sta),
        Err(RPC_E_CHANGED_MODE) => None, // COM is already initialized on this thread.
        Err(_) => return,
    };
    unsafe {
        let Some(bar) = Interface::<TaskbarList3>::from_out(|out| {
            CoCreateInstance(
                &CLSID_TASKBAR_LIST,
                null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_TASKBAR_LIST3,
                out,
            )
        }) else {
            return;
        };
        let v = bar.table();
        if (v.hr_init)(bar.raw()) < 0 || (v.set_state)(bar.raw(), hwnd, state) < 0 {
            return;
        }
        if total != 0 && state == TaskbarProgressState::Normal {
            (v.set_value)(bar.raw(), hwnd, completed.min(total), total);
        }
    }
}
