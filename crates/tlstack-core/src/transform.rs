//! Non-destructive image orientation (90° CW/CCW rotations and H/V flips).
//! Never modifies source files on disk; forms the closed D4 dihedral group so
//! repeated user actions compose intuitively and losslessly.

use crate::image_buf::LinearImage;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

/// Non-destructive orientation transform applied as:
/// 1) `rotation_quarter_turns` × 90° clockwise
/// 2) `flip_h` (horizontal mirror)
/// 3) `flip_v` (vertical mirror)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct Orientation {
    /// Clockwise 90-degree turns in `0..4`.
    pub rotation_quarter_turns: u8,
    pub flip_h: bool,
    pub flip_v: bool,
}

impl Orientation {
    pub const IDENTITY: Self = Self {
        rotation_quarter_turns: 0,
        flip_h: false,
        flip_v: false,
    };

    /// Build from CLI degrees (`0`, `90`, `180`, `270`) and flip flags.
    pub fn from_degrees_and_flips(degrees: u16, flip_h: bool, flip_v: bool) -> Self {
        let q = ((degrees / 90) % 4) as u8;
        Self {
            rotation_quarter_turns: q,
            flip_h,
            flip_v,
        }
    }

    pub fn is_identity(self) -> bool {
        self.rotation_quarter_turns.is_multiple_of(4) && !self.flip_h && !self.flip_v
    }

    pub fn reset(&mut self) {
        *self = Self::IDENTITY;
    }

    /// Rotate the *currently displayed* image 90° clockwise.
    /// Since `R_cw ∘ FlipH = FlipV ∘ R_cw` and `R_cw ∘ FlipV = FlipH ∘ R_cw`,
    /// composing a new CW turn swaps `flip_h` and `flip_v` and advances `rotation` by +1 (mod 4).
    pub fn rotate_cw(&mut self) {
        std::mem::swap(&mut self.flip_h, &mut self.flip_v);
        self.rotation_quarter_turns = (self.rotation_quarter_turns + 1) % 4;
    }

    /// Rotate the *currently displayed* image 90° counter-clockwise.
    pub fn rotate_ccw(&mut self) {
        std::mem::swap(&mut self.flip_h, &mut self.flip_v);
        self.rotation_quarter_turns = (self.rotation_quarter_turns + 3) % 4;
    }

    /// Mirror the *currently displayed* image horizontally (left ↔ right).
    pub fn toggle_flip_h(&mut self) {
        self.flip_h = !self.flip_h;
    }

    /// Mirror the *currently displayed* image vertically (top ↔ bottom).
    pub fn toggle_flip_v(&mut self) {
        self.flip_v = !self.flip_v;
    }

    /// Output `(width, height)` after applying this orientation to an image of size `(w, h)`.
    pub fn output_dimensions(self, w: u32, h: u32) -> (u32, u32) {
        if (self.rotation_quarter_turns % 2) == 1 {
            (h, w)
        } else {
            (w, h)
        }
    }

    /// Short human-readable summary for UI badges / status bars.
    pub fn summary(self) -> String {
        if self.is_identity() {
            return "Original".to_string();
        }
        let mut parts = Vec::new();
        let deg = (self.rotation_quarter_turns % 4) as u16 * 90;
        if deg != 0 {
            parts.push(format!("{deg}°"));
        }
        if self.flip_h {
            parts.push("Flip H".to_string());
        }
        if self.flip_v {
            parts.push("Flip V".to_string());
        }
        parts.join(" · ")
    }

    /// Map a pixel coordinate `(dx, dy)` in the *oriented output* back to `(sx, sy)` in the *source* image.
    #[inline]
    pub fn dst_to_src_px(self, dx: u32, dy: u32, src_w: u32, src_h: u32) -> (u32, u32) {
        let (out_w, out_h) = self.output_dimensions(src_w, src_h);
        // Undo step 3 (flip_v) and step 2 (flip_h)
        let rx = if self.flip_h { out_w - 1 - dx } else { dx };
        let ry = if self.flip_v { out_h - 1 - dy } else { dy };
        // Undo step 1 (CW rotation)
        match self.rotation_quarter_turns % 4 {
            0 => (rx, ry),
            // Forward 90° CW: (sx, sy) -> (src_h - 1 - sy, sx)
            // Inverse: sx = ry, sy = src_h - 1 - rx
            1 => (ry, src_h - 1 - rx),
            // Forward 180°: (sx, sy) -> (src_w - 1 - sx, src_h - 1 - sy)
            2 => (src_w - 1 - rx, src_h - 1 - ry),
            // Forward 270° CW (90° CCW): (sx, sy) -> (sy, src_w - 1 - sx)
            // Inverse: sx = src_w - 1 - ry, sy = rx
            _ => (src_w - 1 - ry, rx),
        }
    }

    /// Map a pixel coordinate `(sx, sy)` in the *source* image to `(dx, dy)` in the *oriented output*
    /// (exact inverse of [`Self::dst_to_src_px`]).
    #[inline]
    pub fn src_to_dst_px(self, sx: u32, sy: u32, src_w: u32, src_h: u32) -> (u32, u32) {
        let (out_w, out_h) = self.output_dimensions(src_w, src_h);
        let (mut dx, mut dy) = match self.rotation_quarter_turns % 4 {
            0 => (sx, sy),
            1 => (src_h - 1 - sy, sx),
            2 => (src_w - 1 - sx, src_h - 1 - sy),
            _ => (sy, src_w - 1 - sx),
        };
        if self.flip_h {
            dx = out_w - 1 - dx;
        }
        if self.flip_v {
            dy = out_h - 1 - dy;
        }
        (dx, dy)
    }

    /// Map a normalized point `(nx, ny)` in `[0, 1]^2` from *source* space to *oriented* space.
    #[inline]
    pub fn map_norm_point(self, nx: f32, ny: f32) -> (f32, f32) {
        let (mut rx, mut ry) = match self.rotation_quarter_turns % 4 {
            0 => (nx, ny),
            1 => (1.0 - ny, nx),
            2 => (1.0 - nx, 1.0 - ny),
            _ => (ny, 1.0 - nx),
        };
        if self.flip_h {
            rx = 1.0 - rx;
        }
        if self.flip_v {
            ry = 1.0 - ry;
        }
        (rx, ry)
    }

    /// Map a normalized point `(nx, ny)` in `[0, 1]^2` from *oriented* space back to *source* space.
    #[inline]
    pub fn unmap_norm_point(self, nx: f32, ny: f32) -> (f32, f32) {
        let rx = if self.flip_h { 1.0 - nx } else { nx };
        let ry = if self.flip_v { 1.0 - ny } else { ny };
        match self.rotation_quarter_turns % 4 {
            0 => (rx, ry),
            1 => (ry, 1.0 - rx),
            2 => (1.0 - rx, 1.0 - ry),
            _ => (1.0 - ry, rx),
        }
    }

    /// Apply this orientation to a 16-bit linear RGB image.
    pub fn apply_to_image(self, img: &LinearImage) -> LinearImage {
        if self.is_identity() || img.width == 0 || img.height == 0 {
            return img.clone();
        }
        let (out_w, out_h) = self.output_dimensions(img.width, img.height);
        let mut out = LinearImage::new_zeroed(out_w, out_h);
        let src_w = img.width as usize;
        let out_w_usize = out_w as usize;
        let src_data = &img.data;

        out.data
            .par_chunks_exact_mut(out_w_usize * 3)
            .enumerate()
            .for_each(|(dy, dst_row)| {
                let dy_u = dy as u32;
                for dx in 0..out_w {
                    let (sx, sy) = self.dst_to_src_px(dx, dy_u, img.width, img.height);
                    let si = (sy as usize * src_w + sx as usize) * 3;
                    let di = (dx as usize) * 3;
                    dst_row[di] = src_data[si];
                    dst_row[di + 1] = src_data[si + 1];
                    dst_row[di + 2] = src_data[si + 2];
                }
            });
        out
    }

    /// Apply this orientation to a packed RGBA8 buffer (e.g. GUI mask overlay).
    pub fn apply_to_rgba8(self, data: &[u8], w: u32, h: u32) -> (Vec<u8>, u32, u32) {
        if self.is_identity() || w == 0 || h == 0 {
            return (data.to_vec(), w, h);
        }
        let (out_w, out_h) = self.output_dimensions(w, h);
        let mut out = vec![0u8; (out_w as usize) * (out_h as usize) * 4];
        let src_w = w as usize;
        let out_w_usize = out_w as usize;

        out.par_chunks_exact_mut(out_w_usize * 4)
            .enumerate()
            .for_each(|(dy, dst_row)| {
                let dy_u = dy as u32;
                for dx in 0..out_w {
                    let (sx, sy) = self.dst_to_src_px(dx, dy_u, w, h);
                    let si = (sy as usize * src_w + sx as usize) * 4;
                    let di = (dx as usize) * 4;
                    dst_row[di..di + 4].copy_from_slice(&data[si..si + 4]);
                }
            });
        (out, out_w, out_h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_asymmetric_image() -> LinearImage {
        let mut img = LinearImage::new_zeroed(13, 9);
        for y in 0..img.height {
            for x in 0..img.width {
                let idx = ((y * img.width + x) * 3) as usize;
                img.data[idx] = (x * 1000 + y * 37) as u16;
                img.data[idx + 1] = (y * 2000 + x * 19) as u16;
                img.data[idx + 2] = ((x * 13 + y * 29) * 100) as u16;
            }
        }
        img
    }

    #[test]
    fn four_rotations_and_double_flips_return_bit_exact_original() {
        let orig = sample_asymmetric_image();

        // 4x Rotate 90° CW (step-by-step on pixels AND via Orientation composition)
        let mut cur = orig.clone();
        let mut o = Orientation::IDENTITY;
        for _ in 0..4 {
            let step = Orientation::from_degrees_and_flips(90, false, false);
            cur = step.apply_to_image(&cur);
            o.rotate_cw();
        }
        assert!(o.is_identity());
        assert_eq!(cur.width, orig.width);
        assert_eq!(cur.height, orig.height);
        assert_eq!(cur.data, orig.data);

        // 4x Rotate 90° CCW
        let mut cur_ccw = orig.clone();
        for _ in 0..4 {
            let step = Orientation::from_degrees_and_flips(270, false, false);
            cur_ccw = step.apply_to_image(&cur_ccw);
            o.rotate_ccw();
        }
        assert!(o.is_identity());
        assert_eq!(cur_ccw.data, orig.data);

        // 2x Flip H
        let fh = Orientation::from_degrees_and_flips(0, true, false);
        assert_eq!(fh.apply_to_image(&fh.apply_to_image(&orig)).data, orig.data);

        // 2x Flip V
        let fv = Orientation::from_degrees_and_flips(0, false, true);
        assert_eq!(fv.apply_to_image(&fv.apply_to_image(&orig)).data, orig.data);
    }

    #[test]
    fn orientation_composition_matches_sequential_pixel_ops() {
        let orig = sample_asymmetric_image();
        let mut o = Orientation::IDENTITY;
        let mut seq = orig.clone();

        // Apply a mixed sequence: FlipH -> RotateCW -> FlipV -> RotateCCW -> RotateCW
        let ops: &[fn(&mut Orientation, &LinearImage) -> LinearImage] = &[
            |o, img| {
                o.toggle_flip_h();
                Orientation::from_degrees_and_flips(0, true, false).apply_to_image(img)
            },
            |o, img| {
                o.rotate_cw();
                Orientation::from_degrees_and_flips(90, false, false).apply_to_image(img)
            },
            |o, img| {
                o.toggle_flip_v();
                Orientation::from_degrees_and_flips(0, false, true).apply_to_image(img)
            },
            |o, img| {
                o.rotate_ccw();
                Orientation::from_degrees_and_flips(270, false, false).apply_to_image(img)
            },
            |o, img| {
                o.rotate_cw();
                Orientation::from_degrees_and_flips(90, false, false).apply_to_image(img)
            },
        ];

        for op in ops {
            seq = op(&mut o, &seq);
            let direct = o.apply_to_image(&orig);
            assert_eq!(direct.width, seq.width);
            assert_eq!(direct.height, seq.height);
            assert_eq!(direct.data, seq.data);
        }
    }

    #[test]
    fn src_to_dst_px_inverts_dst_to_src_px_for_all_d4_elements() {
        let (w, h) = (13u32, 9u32);
        for q in 0..4u8 {
            for fh in [false, true] {
                for fv in [false, true] {
                    let o = Orientation {
                        rotation_quarter_turns: q,
                        flip_h: fh,
                        flip_v: fv,
                    };
                    for (sx, sy) in [(0, 0), (12, 0), (0, 8), (12, 8), (5, 3)] {
                        let (dx, dy) = o.src_to_dst_px(sx, sy, w, h);
                        assert_eq!(o.dst_to_src_px(dx, dy, w, h), (sx, sy));
                    }
                }
            }
        }
    }

    #[test]
    fn norm_point_map_and_unmap_roundtrip_all_d4_elements() {
        for q in 0..4u8 {
            for fh in [false, true] {
                for fv in [false, true] {
                    let o = Orientation {
                        rotation_quarter_turns: q,
                        flip_h: fh,
                        flip_v: fv,
                    };
                    let (mx, my) = o.map_norm_point(0.23, 0.71);
                    let (ux, uy) = o.unmap_norm_point(mx, my);
                    assert!((ux - 0.23).abs() < 1e-6 && (uy - 0.71).abs() < 1e-6);
                }
            }
        }
    }
}
