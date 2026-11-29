use crate::error::{CoreError, CoreResult};
use bytes::Bytes;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Lock-free positional writer backed by a shared OS file descriptor.
#[derive(Clone)]
pub struct RandomAccessFile {
    file: Arc<File>,
}

impl RandomAccessFile {
    pub fn open_or_create(path: &Path, preallocate_size: Option<u64>) -> CoreResult<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)?;

        if let Some(size) = preallocate_size {
            let current_len = file.metadata()?.len();
            if current_len != size {
                // Mark sparse before `set_len` so NTFS avoids synchronous zero-fill on tail writes.
                #[cfg(windows)]
                try_set_sparse_windows(&file);

                file.set_len(size)?;
            }
        }

        Ok(Self {
            file: Arc::new(file),
        })
    }

    pub async fn write_all_at(&self, offset: u64, data: Bytes) -> CoreResult<()> {
        if data.is_empty() {
            return Ok(());
        }
        let file = Arc::clone(&self.file);
        tokio::task::spawn_blocking(move || write_all_at_sync(&file, offset, &data))
            .await
            .map_err(|e| CoreError::Other(format!("blocking write task failed: {e}")))?
    }

    pub async fn write_all_at_reuse(&self, offset: u64, buf: Vec<u8>) -> CoreResult<Vec<u8>> {
        if buf.is_empty() {
            return Ok(buf);
        }
        let file = Arc::clone(&self.file);
        tokio::task::spawn_blocking(move || {
            write_all_at_sync(&file, offset, &buf)?;
            Ok(buf)
        })
        .await
        .map_err(|e| CoreError::Other(format!("blocking write task failed: {e}")))?
    }

    pub async fn sync_data(&self) -> CoreResult<()> {
        let file = Arc::clone(&self.file);
        tokio::task::spawn_blocking(move || file.sync_data().map_err(CoreError::Io))
            .await
            .map_err(|e| CoreError::Other(format!("blocking sync task failed: {e}")))?
    }
}

#[cfg(windows)]
fn try_set_sparse_windows(file: &File) -> bool {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn DeviceIoControl(
            h_device: *mut c_void,
            dw_io_control_code: u32,
            lp_in_buffer: *const c_void,
            n_in_buffer_size: u32,
            lp_out_buffer: *mut c_void,
            n_out_buffer_size: u32,
            lp_bytes_returned: *mut u32,
            lp_overlapped: *mut c_void,
        ) -> i32;
    }

    let handle = file.as_raw_handle();
    let mut bytes_returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut bytes_returned,
            std::ptr::null_mut(),
        )
    };
    ok != 0
}

#[cfg(windows)]
fn write_all_at_sync(file: &File, mut offset: u64, mut buf: &[u8]) -> CoreResult<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = file.seek_write(buf, offset)?;
        if n == 0 {
            return Err(CoreError::Io(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "failed to write whole buffer at offset",
            )));
        }
        offset += n as u64;
        buf = &buf[n..];
    }
    Ok(())
}

#[cfg(unix)]
fn write_all_at_sync(file: &File, mut offset: u64, mut buf: &[u8]) -> CoreResult<()> {
    use std::os::unix::fs::FileExt;
    while !buf.is_empty() {
        let n = file.write_at(buf, offset)?;
        if n == 0 {
            return Err(CoreError::Io(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "failed to write whole buffer at offset",
            )));
        }
        offset += n as u64;
        buf = &buf[n..];
    }
    Ok(())
}

pub fn sanitize_filename(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches(['.', ' ']);
    let mut out = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        if matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || ch.is_control() {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    if out.is_empty() {
        "download.bin".to_string()
    } else {
        out
    }
}

pub fn resolve_unique_filename(dir: &Path, desired: &str) -> (String, PathBuf) {
    let clean = sanitize_filename(desired);
    let candidate = dir.join(&clean);
    let temp = dir.join(format!("{clean}.purrdl"));
    if !candidate.exists() && !temp.exists() {
        return (clean, candidate);
    }

    let path = Path::new(&clean);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&clean);
    let ext = path.extension().and_then(|s| s.to_str());

    for idx in 1..10_000 {
        let name = match ext {
            Some(ext) => format!("{stem} ({idx}).{ext}"),
            None => format!("{stem} ({idx})"),
        };
        let target = dir.join(&name);
        let temp = dir.join(format!("{name}.purrdl"));
        if !target.exists() && !temp.exists() {
            return (name, target);
        }
    }

    let fallback = format!("{stem}_{}.bin", rand::random::<u32>());
    let target = dir.join(&fallback);
    (fallback, target)
}
