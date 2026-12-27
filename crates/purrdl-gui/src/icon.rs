//! Shared by the PE resource compiler and the runtime tray/window icons.

/// Sample in the original 32-unit coordinate system. The ears, body and arrow
/// are symmetric about x=16, so only one half of the geometry is needed.
fn sample(x: f32, y: f32) -> Option<[f32; 3]> {
    let x = (x - 16.0).abs();
    let dx = (x - 7.0).max(0.0);
    let dy = y - y.clamp(14.0, 23.0);
    let body = dx * dx + dy * dy <= 49.0;
    // Ear vertices: (9.5, 2), (12, 12), (2.5, 9).
    let ear = y >= 2.0 + (x - 9.5) * 4.0 && y >= 11.5 - x && y <= 9.0 + (x - 2.5) * 3.0 / 9.5;
    if !body && !ear {
        return None;
    }

    let stem = x <= 1.8 && (11.5..=20.0).contains(&y);
    let head = y >= 18.5 && y <= 25.0 - x * 6.5 / 5.5;
    let base = x <= 5.5 && (26.0..=27.6).contains(&y);
    if stem || head || base {
        return Some([255.0; 3]);
    }
    let t = y / 32.0;
    Some([99.0 + 25.0 * t, 102.0 - 44.0 * t, 241.0 - 4.0 * t])
}

pub fn render(size: u32) -> (Vec<u8>, u32, u32) {
    let size = size.clamp(16, 256);
    let scale = 32.0 / size as f32;
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let mut rgb = [0.0; 3];
            let mut count = 0;
            for sy in 0..4 {
                for sx in 0..4 {
                    let u = (x as f32 + (sx as f32 + 0.5) / 4.0) * scale;
                    let v = (y as f32 + (sy as f32 + 0.5) / 4.0) * scale;
                    if let Some(color) = sample(u, v) {
                        for (sum, value) in rgb.iter_mut().zip(color) {
                            *sum += value;
                        }
                        count += 1;
                    }
                }
            }
            // Straight alpha: do not blend the perimeter against black.
            pixels.extend(rgb.map(|sum| (sum / count.max(1) as f32).round() as u8));
            pixels.push(((count * 255 + 8) / 16) as u8);
        }
    }
    (pixels, size, size)
}
