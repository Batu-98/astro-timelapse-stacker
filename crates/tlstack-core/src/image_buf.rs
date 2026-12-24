use crate::error::{Result, TlError};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Compact 16-bit linear RGB image buffer.
/// Values in `0..=65535` map linearly to `[0.0, 1.0]`.
/// Interleaved layout: `[R0, G0, B0, R1, G1, B1, ...]`.
#[derive(Clone, Debug)]
pub struct LinearImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u16>,
}

impl LinearImage {
    pub fn new_zeroed(width: u32, height: u32) -> Self {
        let len = (width as usize) * (height as usize) * 3;
        Self {
            width,
            height,
            data: vec![0u16; len],
        }
    }

    pub fn from_raw(width: u32, height: u32, data: Vec<u16>) -> Result<Self> {
        let expected = (width as usize) * (height as usize) * 3;
        if data.len() != expected {
            return Err(TlError::InvalidConfig(format!(
                "LinearImage buffer length {} != expected {}",
                data.len(),
                expected
            )));
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    #[inline]
    pub fn pixel_count(&self) -> usize {
        (self.width as usize) * (self.height as usize)
    }

    #[inline]
    pub fn get_rgb_f32(&self, x: u32, y: u32) -> [f32; 3] {
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 3;
        const INV: f32 = 1.0 / 65535.0;
        [
            self.data[idx] as f32 * INV,
            self.data[idx + 1] as f32 * INV,
            self.data[idx + 2] as f32 * INV,
        ]
    }

    #[inline]
    pub fn set_rgb_f32(&mut self, x: u32, y: u32, rgb: [f32; 3]) {
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 3;
        self.data[idx] = float_to_u16(rgb[0]);
        self.data[idx + 1] = float_to_u16(rgb[1]);
        self.data[idx + 2] = float_to_u16(rgb[2]);
    }

    /// Compute Rec.709 linear luminance image (`width * height` f32 values in `[0.0, 1.0]`).
    pub fn luminance(&self) -> Vec<f32> {
        let n = self.pixel_count();
        let mut out = vec![0.0f32; n];
        const INV: f32 = 1.0 / 65535.0;
        for (i, dst) in out.iter_mut().enumerate() {
            let base = i * 3;
            let r = self.data[base] as f32 * INV;
            let g = self.data[base + 1] as f32 * INV;
            let b = self.data[base + 2] as f32 * INV;
            *dst = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        }
        out
    }

    /// Fast downsampled 8-bit sRGB preview buffer (RGB interleaved) for GUI display.
    pub fn to_srgb_u8_preview(&self, max_dim: u32, exposure_stops: f32) -> (u32, u32, Vec<u8>) {
        let scale = ((self.width.max(self.height) as f32) / (max_dim.max(1) as f32)).max(1.0);
        let pw = ((self.width as f32) / scale).round().max(1.0) as u32;
        let ph = ((self.height as f32) / scale).round().max(1.0) as u32;
        let gain = 2.0f32.powf(exposure_stops);
        let mut out = vec![0u8; (pw as usize) * (ph as usize) * 3];

        // One table lookup per sample instead of a `powf`: this runs on every preview redraw.
        let lut: Vec<u8> = (0..=u16::MAX)
            .map(|v| (linear_to_srgb((v as f32 * (1.0 / 65535.0) * gain).clamp(0.0, 1.0)) * 255.0 + 0.5) as u8)
            .collect();
        let sw = self.width as usize;
        let cols: Vec<usize> = (0..pw)
            .map(|px| (((px as f32 + 0.5) * scale) as u32).min(self.width - 1) as usize * 3)
            .collect();
        for (py, dst_row) in out.chunks_mut(pw as usize * 3).enumerate() {
            let sy = (((py as f32 + 0.5) * scale) as u32).min(self.height - 1) as usize;
            let src_row = &self.data[sy * sw * 3..(sy + 1) * sw * 3];
            for (dst, &sx) in dst_row.chunks_mut(3).zip(&cols) {
                dst[0] = lut[src_row[sx] as usize];
                dst[1] = lut[src_row[sx + 1] as usize];
                dst[2] = lut[src_row[sx + 2] as usize];
            }
        }
        (pw, ph, out)
    }
}

#[inline]
pub fn float_to_u16(v: f32) -> u16 {
    (v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16
}

#[inline]
pub fn linear_to_srgb(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.0031308 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

#[inline]
pub fn srgb_to_linear(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
pub fn linear_to_rec709(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v < 0.018 {
        4.5 * v
    } else {
        1.099 * v.powf(0.45) - 0.099
    }
}

/// 2x2 Bayer Color Filter Array pattern.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CfaPattern {
    Rggb,
    Bggr,
    Grbg,
    Gbrg,
}

impl CfaPattern {
    /// Returns channel index: 0 = R, 1 = G, 2 = B for pixel (x, y).
    #[inline]
    pub fn color_at(self, x: u32, y: u32) -> u8 {
        let odd_x = (x & 1) as u8;
        let odd_y = (y & 1) as u8;
        match self {
            CfaPattern::Rggb => match (odd_x, odd_y) {
                (0, 0) => 0,
                (1, 0) | (0, 1) => 1,
                _ => 2,
            },
            CfaPattern::Bggr => match (odd_x, odd_y) {
                (0, 0) => 2,
                (1, 0) | (0, 1) => 1,
                _ => 0,
            },
            CfaPattern::Grbg => match (odd_x, odd_y) {
                (0, 0) | (1, 1) => 1,
                (1, 0) => 0,
                _ => 2,
            },
            CfaPattern::Gbrg => match (odd_x, odd_y) {
                (0, 0) | (1, 1) => 1,
                (1, 0) => 2,
                _ => 0,
            },
        }
    }

    /// Returns Bayer sub-plane index in 0..4 (`(y&1)*2 + (x&1)`).
    #[inline]
    pub fn phase(x: u32, y: u32) -> usize {
        (((y & 1) << 1) | (x & 1)) as usize
    }
}

/// Raw single-channel Bayer sensor frame prior to demosaicing.
#[derive(Clone, Debug)]
pub struct BayerImage {
    pub width: u32,
    pub height: u32,
    pub cfa: CfaPattern,
    pub data: Vec<f32>,
    /// Per-phase black levels `[p00, p01, p10, p11]` in native sensor units.
    pub black_levels: [f32; 4],
    /// Per-phase white levels `[p00, p01, p10, p11]` in native sensor units.
    pub white_levels: [f32; 4],
    /// Camera white-balance multipliers `[R, G, B]`, normalized so G = 1.0.
    pub wb_multipliers: [f32; 3],
    /// 3x3 camera-RGB -> linear sRGB matrix (row-major).
    pub cam_to_srgb: [[f32; 3]; 3],
}

impl BayerImage {
    pub fn pixel_count(&self) -> usize {
        (self.width as usize) * (self.height as usize)
    }
}

/// Decoded raw or RGB frame before pipeline normalization.
#[derive(Clone, Debug)]
pub enum DecodedFrame {
    Bayer(BayerImage),
    LinearRgb(LinearImage),
}

impl DecodedFrame {
    pub fn dimensions(&self) -> (u32, u32) {
        match self {
            DecodedFrame::Bayer(b) => (b.width, b.height),
            DecodedFrame::LinearRgb(img) => (img.width, img.height),
        }
    }
}

/// Sky Mask in `[0.0, 1.0]`: `1.0` = sky (star-aligned), `0.0` = foreground ground (frozen).
#[derive(Clone, Debug)]
pub struct SkyMask {
    pub width: u32,
    pub height: u32,
    pub alpha: Vec<f32>,
}

impl SkyMask {
    /// Full-sky mask (all 1.0): aligns entire frame without foreground freezing.
    pub fn full_sky(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            alpha: vec![1.0; (width as usize) * (height as usize)],
        }
    }

    /// Empty mask (all 0.0): all ground until painted.
    pub fn empty(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            alpha: vec![0.0; (width as usize) * (height as usize)],
        }
    }

    /// Straight horizon line mask: sky above the line from `(x0, y0)` to `(x1, y1)` with linear transition band `feather_px`.
    pub fn from_horizon_line(
        width: u32,
        height: u32,
        y_left: f32,
        y_right: f32,
        feather_px: f32,
    ) -> Self {
        let mut alpha = vec![0.0f32; (width as usize) * (height as usize)];
        let w_denom = (width.saturating_sub(1)).max(1) as f32;
        let half_f = (feather_px * 0.5).max(0.5);

        for y in 0..height {
            let yf = y as f32;
            let row_off = (y as usize) * (width as usize);
            for x in 0..width {
                let t = x as f32 / w_denom;
                let horizon_y = y_left + (y_right - y_left) * t;
                // Above horizon (yf < horizon_y) -> sky (1.0); below -> ground (0.0)
                let dist = horizon_y - yf;
                let a = ((dist + half_f) / (2.0 * half_f)).clamp(0.0, 1.0);
                // Smoothstep for natural transition
                alpha[row_off + x as usize] = a * a * (3.0 - 2.0 * a);
            }
        }
        Self {
            width,
            height,
            alpha,
        }
    }

    /// Straight-line mask through pixel points `a` and `b` (any direction, extended to the mask
    /// borders): the side containing `sky_ref` is sky, the other side ground, with a `feather_px`
    /// transition band. Unlike [`Self::from_horizon_line`] this also represents vertical horizons
    /// and "sky below the line", which rotated / flipped previews need.
    pub fn from_line_through(
        width: u32,
        height: u32,
        a: (f32, f32),
        b: (f32, f32),
        sky_ref: (f32, f32),
        feather_px: f32,
    ) -> Self {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = (dx * dx + dy * dy).sqrt().max(1e-6);
        let (nx, ny) = (-dy / len, dx / len);
        let side = |x: f32, y: f32| (x - a.0) * nx + (y - a.1) * ny;
        let sign = if side(sky_ref.0, sky_ref.1) >= 0.0 { 1.0 } else { -1.0 };
        let half_f = (feather_px * 0.5).max(0.5);
        let mut alpha = vec![0.0f32; (width as usize) * (height as usize)];
        for y in 0..height {
            let row_off = (y as usize) * (width as usize);
            for x in 0..width {
                let dist = sign * side(x as f32, y as f32);
                let t = ((dist + half_f) / (2.0 * half_f)).clamp(0.0, 1.0);
                alpha[row_off + x as usize] = t * t * (3.0 - 2.0 * t);
            }
        }
        Self {
            width,
            height,
            alpha,
        }
    }

    /// Paint a circular brush stroke (set `paint_sky = true` for sky, `false` to erase to ground).
    pub fn paint_circle(&mut self, cx: f32, cy: f32, radius: f32, hardness: f32, paint_sky: bool) {
        self.paint_stroke((cx, cy), (cx, cy), radius, hardness, paint_sky);
    }

    /// Paint one straight piece of a brush stroke, without gaps however long it is. Returns the
    /// pixels that may have changed as `[x0, y0, x1, y1]`, ends included.
    pub fn paint_stroke(
        &mut self,
        from: (f32, f32),
        to: (f32, f32),
        radius: f32,
        hardness: f32,
        paint_sky: bool,
    ) -> [u32; 4] {
        let r = radius.max(1.0);
        let hard = hardness.clamp(0.0, 1.0);
        let (right, bottom) = (self.width.saturating_sub(1) as f32, self.height.saturating_sub(1) as f32);
        let x0 = (from.0.min(to.0) - r).floor().clamp(0.0, right) as u32;
        let x1 = (from.0.max(to.0) + r).ceil().clamp(0.0, right) as u32;
        let y0 = (from.1.min(to.1) - r).floor().clamp(0.0, bottom) as u32;
        let y1 = (from.1.max(to.1) + r).ceil().clamp(0.0, bottom) as u32;
        let target = if paint_sky { 1.0 } else { 0.0 };
        let (vx, vy) = (to.0 - from.0, to.1 - from.1);
        let len2 = vx * vx + vy * vy;
        let w = self.width as usize;
        if w == 0 || self.height == 0 {
            return [0; 4];
        }

        self.alpha[y0 as usize * w..(y1 as usize + 1) * w]
            .par_chunks_exact_mut(w)
            .enumerate()
            .for_each(|(row, line)| {
                let py = (y0 as usize + row) as f32 - from.1;
                for x in x0..=x1 {
                    let px = x as f32 - from.0;
                    // Nearest point of the piece.
                    let t = if len2 > 0.0 { ((px * vx + py * vy) / len2).clamp(0.0, 1.0) } else { 0.0 };
                    let (dx, dy) = (px - t * vx, py - t * vy);
                    let d = (dx * dx + dy * dy).sqrt() / r;
                    if d <= 1.0 {
                        let strength = if d <= hard {
                            1.0
                        } else {
                            let u = (1.0 - d) / (1.0 - hard).max(1e-4);
                            u * u * (3.0 - 2.0 * u)
                        };
                        let cur = line[x as usize];
                        line[x as usize] = cur + (target - cur) * strength;
                    }
                }
            });
        [x0, y0, x1, y1]
    }

    /// Return a feathered (Gaussian-like 3-pass separable box blur) copy of the mask.
    pub fn feathered(&self, radius_px: f32) -> Self {
        if radius_px <= 0.5 {
            return self.clone();
        }
        let w = self.width as usize;
        let h = self.height as usize;
        let mut src = self.alpha.clone();
        let mut tmp = vec![0.0f32; w * h];

        // 3-pass box blur with Kovesi's mixed-width schedule so effective Gaussian sigma
        // scales linearly with `radius_px` across both Proxy and Full-Res images.
        let sigma = (radius_px / 1.732_050_8).max(0.5);
        let w_ideal = (4.0 * sigma * sigma + 1.0).sqrt();
        let mut wl = w_ideal.floor() as isize;
        if wl % 2 == 0 {
            wl -= 1;
        }
        wl = wl.max(1);
        let m_num = 3.0 * ((wl * wl + 4 * wl + 3) as f32) - 12.0 * sigma * sigma;
        let m = (m_num / (4 * wl + 4) as f32).round().clamp(0.0, 3.0) as usize;
        let r_lo = (wl - 1) / 2;
        let r_hi = r_lo + 1;

        for pass in 0..3 {
            let box_r = if pass < m { r_lo } else { r_hi }.max(1);
            // Horizontal pass
            for y in 0..h {
                let row = y * w;
                let mut acc = 0.0f32;
                let diam = (2 * box_r + 1) as f32;
                for dx in -box_r..=box_r {
                    let sx = dx.clamp(0, (w as isize) - 1) as usize;
                    acc += src[row + sx];
                }
                tmp[row] = acc / diam;
                for x in 1..w {
                    let add_x = (x as isize + box_r).min(w as isize - 1) as usize;
                    let rem_x = (x as isize - box_r - 1).max(0) as usize;
                    acc += src[row + add_x] - src[row + rem_x];
                    tmp[row + x] = acc / diam;
                }
            }
            // Vertical pass
            for x in 0..w {
                let mut acc = 0.0f32;
                let diam = (2 * box_r + 1) as f32;
                for dy in -box_r..=box_r {
                    let sy = dy.clamp(0, (h as isize) - 1) as usize;
                    acc += tmp[sy * w + x];
                }
                src[x] = acc / diam;
                for y in 1..h {
                    let add_y = (y as isize + box_r).min(h as isize - 1) as usize;
                    let rem_y = (y as isize - box_r - 1).max(0) as usize;
                    acc += tmp[add_y * w + x] - tmp[rem_y * w + x];
                    src[y * w + x] = acc / diam;
                }
            }
        }
        Self {
            width: self.width,
            height: self.height,
            alpha: src,
        }
    }

    /// Resize mask to target dimensions using bilinear interpolation.
    pub fn resized(&self, target_w: u32, target_h: u32) -> Self {
        if self.width == target_w && self.height == target_h {
            return self.clone();
        }
        let mut out = vec![0.0f32; (target_w as usize) * (target_h as usize)];
        let sx_scale = (self.width as f32) / (target_w.max(1) as f32);
        let sy_scale = (self.height as f32) / (target_h.max(1) as f32);
        for y in 0..target_h {
            let fy = ((y as f32 + 0.5) * sy_scale - 0.5).clamp(0.0, (self.height - 1) as f32);
            let y0 = fy.floor() as u32;
            let y1 = (y0 + 1).min(self.height - 1);
            let wy = fy - y0 as f32;
            for x in 0..target_w {
                let fx = ((x as f32 + 0.5) * sx_scale - 0.5).clamp(0.0, (self.width - 1) as f32);
                let x0 = fx.floor() as u32;
                let x1 = (x0 + 1).min(self.width - 1);
                let wx = fx - x0 as f32;
                let a00 = self.get(x0, y0);
                let a10 = self.get(x1, y0);
                let a01 = self.get(x0, y1);
                let a11 = self.get(x1, y1);
                let top = a00 + (a10 - a00) * wx;
                let bot = a01 + (a11 - a01) * wx;
                out[(y as usize) * (target_w as usize) + (x as usize)] = top + (bot - top) * wy;
            }
        }
        Self {
            width: target_w,
            height: target_h,
            alpha: out,
        }
    }

    #[inline]
    pub fn get(&self, x: u32, y: u32) -> f32 {
        self.alpha[(y as usize) * (self.width as usize) + (x as usize)]
    }

    /// Bilinear sample at floating-point coordinate `(x, y)`. Returns `0.0` outside image bounds.
    #[inline]
    pub fn sample_bilinear(&self, x: f32, y: f32) -> f32 {
        if x < 0.0 || y < 0.0 || x > (self.width - 1) as f32 || y > (self.height - 1) as f32 {
            return 0.0;
        }
        let x0 = x.floor() as u32;
        let y0 = y.floor() as u32;
        let x1 = (x0 + 1).min(self.width - 1);
        let y1 = (y0 + 1).min(self.height - 1);
        let wx = x - x0 as f32;
        let wy = y - y0 as f32;
        let a00 = self.get(x0, y0);
        let a10 = self.get(x1, y0);
        let a01 = self.get(x0, y1);
        let a11 = self.get(x1, y1);
        let top = a00 + (a10 - a00) * wx;
        let bot = a01 + (a11 - a01) * wx;
        top + (bot - top) * wy
    }

    /// Check if mask is effectively all-sky (allows skipping ground stacking & blending).
    pub fn is_all_sky(&self) -> bool {
        self.alpha.iter().all(|&a| a >= 0.999)
    }

    /// Save mask as an 8-bit grayscale PNG.
    pub fn save_png(&self, path: &Path) -> Result<()> {
        let file = std::fs::File::create(path)?;
        let writer = std::io::BufWriter::new(file);
        let mut encoder = png::Encoder::new(writer, self.width, self.height);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_depth(png::BitDepth::Eight);
        let mut png_writer = encoder.write_header().map_err(|e| TlError::ImageEncode {
            path: path.to_path_buf(),
            message: e.to_string(),
        })?;
        let bytes: Vec<u8> = self
            .alpha
            .iter()
            .map(|&a| (a.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)
            .collect();
        png_writer
            .write_image_data(&bytes)
            .map_err(|e| TlError::ImageEncode {
                path: path.to_path_buf(),
                message: e.to_string(),
            })?;
        Ok(())
    }

    /// Load mask from a grayscale/RGB PNG (red/luma channel interpreted as sky alpha).
    pub fn load_png(path: &Path) -> Result<Self> {
        let img = image::open(path)
            .map_err(|e| TlError::ImageDecode {
                path: path.to_path_buf(),
                message: e.to_string(),
            })?
            .to_luma8();
        let (width, height) = img.dimensions();
        let alpha = img.as_raw().iter().map(|&v| v as f32 / 255.0).collect();
        Ok(Self {
            width,
            height,
            alpha,
        })
    }
}

#[cfg(test)]
mod line_mask_tests {
    use super::SkyMask;

    #[test]
    fn line_through_matches_horizon_line_for_sky_above() {
        let a = SkyMask::from_horizon_line(40, 30, 12.0, 12.0, 4.0);
        let b = SkyMask::from_line_through(40, 30, (0.0, 12.0), (39.0, 12.0), (20.0, 0.0), 4.0);
        for (x, y) in a.alpha.iter().zip(&b.alpha) {
            assert!((x - y).abs() < 1e-4);
        }
    }

    #[test]
    fn line_through_supports_vertical_horizon_and_sky_below() {
        // Vertical horizon at x = 10 with the sky on the right.
        let m = SkyMask::from_line_through(40, 30, (10.0, 0.0), (10.0, 29.0), (39.0, 15.0), 2.0);
        assert_eq!(m.get(0, 15), 0.0);
        assert_eq!(m.get(30, 15), 1.0);
        // Horizontal horizon at y = 12 with the sky below it.
        let m = SkyMask::from_line_through(40, 30, (0.0, 12.0), (39.0, 12.0), (20.0, 29.0), 2.0);
        assert_eq!(m.get(20, 0), 0.0);
        assert_eq!(m.get(20, 25), 1.0);
    }
}
