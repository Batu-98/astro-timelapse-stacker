//! Draws stars into a plane, one stamp each.

use super::{lanczos, AREA, N, R};
use rayon::prelude::*;

/// Rows drawn as one piece. Fixed, so the additions happen in the same order on any computer.
const BAND: usize = 64;

/// Makes `out` the sum of all stamps on an empty `w` x `h` plane. `stamp(i, out)` gives star `i`
/// as it looks centred on a pixel. What was in `out` is lost, but its memory is used again: new
/// memory for a whole plane takes time.
pub(crate) fn draw_stars(
    out: &mut Vec<f32>,
    (w, h): (usize, usize),
    at: &[(f32, f32)],
    stamp: impl Fn(usize, &mut [f32; AREA]) + Sync,
) {
    let mut bands: Vec<Vec<u32>> = vec![Vec::new(); h.div_ceil(BAND)];
    for (i, (_, y)) in at.iter().enumerate() {
        let top = y.floor() as isize - (R + 3) as isize;
        let (first, last) = (top.max(0) as usize / BAND, (top + (N + 6) as isize).clamp(0, h as isize - 1) as usize / BAND);
        for band in bands.iter_mut().take(last + 1).skip(first) {
            band.push(i as u32);
        }
    }
    if out.len() != w * h {
        *out = vec![0.0; w * h];
    }
    out.par_chunks_mut(BAND * w).zip(&bands).enumerate().for_each(|(b, (rows, stars))| {
        rows.fill(0.0);
        let first_row = (b * BAND) as isize;
        let end_row = first_row + (rows.len() / w) as isize;
        let mut p = [0.0f32; AREA];
        for i in stars {
            let i = *i as usize;
            let (x, y) = at[i];
            let (fx, fy) = (x.floor(), y.floor());
            let (wx, wy) = (lanczos(x - fx), lanczos(y - fy));
            let (left, top) = (fx as isize - (R + 3) as isize, fy as isize - (R + 3) as isize);
            let (from, to) = ((-left).max(0) as usize, (w as isize - left).clamp(0, (N + 7) as isize) as usize);
            // The rows of the star in this band, and the rows of the stamp they are made of.
            let first = (first_row - top).max(0) as usize;
            let last = (end_row - top).clamp(0, (N + 7) as isize) as usize;
            if from >= to || first >= last {
                continue;
            }
            stamp(i, &mut p);
            let mut wide = [[0.0f32; N + 7]; N];
            let needed = first.saturating_sub(7)..last.min(N);
            for (line, src) in wide[needed.clone()].iter_mut().zip(&p.as_chunks::<N>().0[needed]) {
                for (k, weight) in wx.iter().enumerate() {
                    line[k..k + N].iter_mut().zip(src).for_each(|(o, s)| *o += weight * s);
                }
            }
            for r in first..last {
                let start = (top + r as isize - first_row) as usize * w + (left + from as isize) as usize;
                let line = &mut rows[start..start + to - from];
                for (k, weight) in wy.iter().enumerate() {
                    if let Some(src) = r.checked_sub(k).and_then(|s| wide.get(s)) {
                        line.iter_mut().zip(&src[from..to]).for_each(|(o, s)| *o += weight * s);
                    }
                }
            }
        }
    });
}

/// Whether the stamp of a star at (x, y) covers a pixel that is `wanted`.
pub(crate) fn covers((w, h): (usize, usize), (x, y): (f32, f32), wanted: impl Fn(usize) -> bool) -> bool {
    let span = |p: f32, n: usize| {
        let start = p.floor() as isize - (R + 3) as isize;
        start.clamp(0, n as isize) as usize..(start + (N + 7) as isize).clamp(0, n as isize) as usize
    };
    span(y, h).any(|yy| span(x, w).any(|xx| wanted(yy * w + xx)))
}

/// The value a stamp drawn at (x, y) has at the pixel (px, py) next to it.
pub(crate) fn drawn_value(stamp: &[f32; AREA], (x, y): (f32, f32), (px, py): (usize, usize)) -> f32 {
    let (fx, fy) = (x.floor(), y.floor());
    let (wx, wy) = (lanczos(x - fx), lanczos(y - fy));
    let (dx, dy) = (px as isize - fx as isize, py as isize - fy as isize);
    let mut sum = 0.0;
    for (j, b) in wy.iter().enumerate() {
        for (i, a) in wx.iter().enumerate() {
            let (sx, sy) = (dx - i as isize + 3 + R as isize, dy - j as isize + 3 + R as isize);
            if (0..N as isize).contains(&sx) && (0..N as isize).contains(&sy) {
                sum += a * b * stamp[sy as usize * N + sx as usize];
            }
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::super::{cut, testsky::Shape};
    use super::*;

    #[test]
    fn a_drawn_star_is_its_shape_at_the_right_place() {
        let shape = Shape::coma(0.5, 0.6);
        let raster = shape.raster(0.0, 0.0);
        let light: f32 = 1.0 / raster[R * N + R] * shape.at(0.0, 0.0);
        // One in the middle, one across a band and the frame border.
        let at = [(60.3f32, 63.7f32), (2.2, 126.9)];
        // The buffer of an earlier drawing is used again.
        let mut plane = vec![7.0; 140 * 150];
        draw_stars(&mut plane, (140, 150), &at, |_, out| out.copy_from_slice(&raster));
        for (y, row) in plane.chunks(140).enumerate() {
            for (x, v) in row.iter().enumerate() {
                let truth: f32 = at
                    .iter()
                    .map(|s| (x as f32 - s.0, y as f32 - s.1))
                    .filter(|d| d.0.hypot(d.1) < 18.0)
                    .map(|d| shape.at(d.0, d.1) / light)
                    .sum();
                assert!((v - truth).abs() < 1e-3, "{x},{y}: {v} instead of {truth}");
            }
        }
        for y in 0..150 {
            for x in 0..140 {
                let drawn = plane[y * 140 + x] != 0.0;
                assert!(!drawn || at.iter().any(|s| covers((140, 150), *s, |i| i == y * 140 + x)));
            }
        }
        let mut back = [0.0; AREA];
        cut(&plane, (140, 150), at[0].0, at[0].1, &mut back);
        assert!(back.iter().zip(&raster).all(|(a, b)| (a - b).abs() < 1e-3));
        let mut stamp = [0.0; AREA];
        stamp.copy_from_slice(&raster);
        let value = drawn_value(&stamp, at[0], (60, 64));
        assert!((value - plane[64 * 140 + 60]).abs() < 1e-6);
    }
}
