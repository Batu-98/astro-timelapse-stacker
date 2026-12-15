use crate::align::StarTransform;
use crate::image_buf::{LinearImage, SkyMask};

/// Sample a `LinearImage` at floating-point coordinates `(x, y)` using Catmull-Rom (bicubic)
/// interpolation, returning linear RGB in `[0.0, 1.0]`.
/// Returns `None` if `(x, y)` falls outside the valid image bounds.
#[inline]
pub fn sample_catmull_rom(img: &LinearImage, x: f32, y: f32) -> Option<[f32; 3]> {
    let w = img.width as i32;
    let h = img.height as i32;
    if x < 0.0 || y < 0.0 || x > (w - 1) as f32 || y > (h - 1) as f32 {
        return None;
    }

    let ix = x.floor() as i32;
    let iy = y.floor() as i32;
    let fx = x - ix as f32;
    let fy = y - iy as f32;

    let wx = catmull_rom_weights(fx);
    let wy = catmull_rom_weights(fy);

    const INV: f32 = 1.0 / 65535.0;
    let mut r = 0.0f32;
    let mut g = 0.0f32;
    let mut b = 0.0f32;

    if ix >= 1 && ix <= w - 3 && iy >= 1 && iy <= h - 3 {
        let w_usize = w as usize;
        let x0 = (ix - 1) as usize;
        let y0 = (iy - 1) as usize;
        for dy in 0..4usize {
            let row_start = ((y0 + dy) * w_usize + x0) * 3;
            let taps = &img.data[row_start..row_start + 12];
            let ky = wy[dy];
            let rr = taps[0] as f32 * wx[0]
                + taps[3] as f32 * wx[1]
                + taps[6] as f32 * wx[2]
                + taps[9] as f32 * wx[3];
            let rg = taps[1] as f32 * wx[0]
                + taps[4] as f32 * wx[1]
                + taps[7] as f32 * wx[2]
                + taps[10] as f32 * wx[3];
            let rb = taps[2] as f32 * wx[0]
                + taps[5] as f32 * wx[1]
                + taps[8] as f32 * wx[2]
                + taps[11] as f32 * wx[3];
            r += rr * ky;
            g += rg * ky;
            b += rb * ky;
        }
    } else {
        for dy in -1..=2 {
            let sy = (iy + dy).clamp(0, h - 1) as usize;
            let row_off = sy * (w as usize);
            let ky = wy[(dy + 1) as usize];

            let mut rr = 0.0f32;
            let mut rg = 0.0f32;
            let mut rb = 0.0f32;

            for dx in -1..=2 {
                let sx = (ix + dx).clamp(0, w - 1) as usize;
                let idx = (row_off + sx) * 3;
                let kx = wx[(dx + 1) as usize];
                rr += img.data[idx] as f32 * kx;
                rg += img.data[idx + 1] as f32 * kx;
                rb += img.data[idx + 2] as f32 * kx;
            }
            r += rr * ky;
            g += rg * ky;
            b += rb * ky;
        }
    }

    Some([
        (r * INV).clamp(0.0, 1.0),
        (g * INV).clamp(0.0, 1.0),
        (b * INV).clamp(0.0, 1.0),
    ])
}

#[inline]
fn catmull_rom_weights(t: f32) -> [f32; 4] {
    let t2 = t * t;
    let t3 = t2 * t;
    [
        -0.5 * t + t2 - 0.5 * t3,
        1.0 - 2.5 * t2 + 1.5 * t3,
        0.5 * t + 2.0 * t2 - 1.5 * t3,
        -0.5 * t2 + 0.5 * t3,
    ]
}

/// Sample a neighbor frame aligned to the reference frame at `(x_ref, y_ref)`.
///
/// If `sky_mask` is provided (Freeze Ground mode), the mask is also sampled at the mapped
/// source coordinate: if the mapped source pixel came from *outside* the sky mask (e.g., a
/// mountain ridge or tree), this returns `None` so foreground pixels never bleed into the sky stack.
#[inline]
pub fn sample_warped_sky(
    src: &LinearImage,
    transform: &StarTransform,
    x_ref: u32,
    y_ref: u32,
    sky_mask: Option<&SkyMask>,
) -> Option<[f32; 3]> {
    let (sx, sy) = transform.map_point(x_ref as f32, y_ref as f32);
    if let Some(mask) = sky_mask {
        // Reject pixels whose warped source location lies in the frozen foreground
        if mask.sample_bilinear(sx, sy) < 0.45 {
            return None;
        }
    }
    sample_catmull_rom(src, sx, sy)
}
