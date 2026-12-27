#[path = "src/icon.rs"]
mod icon;

use std::{env, fs, path::PathBuf};

fn make_ico() -> Vec<u8> {
    const SIZES: [u32; 4] = [16, 32, 48, 256];
    let mut ico = vec![0, 0, 1, 0, SIZES.len() as u8, 0];
    ico.resize(6 + 16 * SIZES.len(), 0);
    for (i, size) in SIZES.into_iter().enumerate() {
        let offset = ico.len();
        let (rgba, _, _) = icon::render(size);
        let mask_stride = size.div_ceil(32) as usize * 4;
        let mut mask = vec![0; mask_stride * size as usize];

        // BITMAPINFOHEADER. Height covers the bottom-up XOR and AND planes.
        ico.extend(40u32.to_le_bytes());
        ico.extend(size.to_le_bytes());
        ico.extend((size * 2).to_le_bytes());
        ico.extend([1, 0, 32, 0]); // planes, bits per pixel
        ico.extend([0; 24]); // BI_RGB, remaining optional fields
        for (y, row) in rgba.chunks_exact(size as usize * 4).rev().enumerate() {
            for (x, &[r, g, b, a]) in row.as_chunks::<4>().0.iter().enumerate() {
                ico.extend([b, g, r, a]);
                if a == 0 {
                    mask[y * mask_stride + x / 8] |= 0x80 >> (x % 8);
                }
            }
        }
        ico.extend(mask);

        let length = (ico.len() - offset) as u32;
        let entry = &mut ico[6 + 16 * i..][..16];
        // The ICO directory uses zero for a 256-pixel dimension.
        entry[..8].copy_from_slice(&[size as u8, size as u8, 0, 0, 1, 0, 32, 0]);
        entry[8..12].copy_from_slice(&length.to_le_bytes());
        entry[12..].copy_from_slice(&(offset as u32).to_le_bytes());
    }
    ico
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/icon.rs");
    let ico = PathBuf::from(env::var_os("OUT_DIR").expect("missing OUT_DIR")).join("purrdl.ico");
    fs::write(&ico, make_ico()).expect("failed to write PurrDL icon");

    #[cfg(windows)]
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon(ico.to_str().expect("invalid icon path"))
            .set("ProductName", "PurrDL")
            .set("FileDescription", "PurrDL Multi-Threaded Download Manager")
            .set(
                "LegalCopyright",
                "Copyright (C) PurrDL Contributors (GPL-3.0-or-later)",
            )
            .compile()
            .expect(
                "failed to embed PurrDL icon and version resources; check the Windows SDK (rc.exe)",
            );
    }
}
