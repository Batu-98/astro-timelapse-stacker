//! Star correction: learns how the lens smears stars and puts the smeared light back.
//!
//! The lens draws the same star differently in each part of the frame. [`SmearMap`] holds that
//! shape for a grid of regions, learned from the good stars of the sequence itself.

mod apply;
mod draw;
mod find;
mod map;
mod measure;
mod prepare;
mod run;
mod track;
#[cfg(test)]
mod testsky;

pub use apply::{apply_fixes, blend, fixes_from_one_frame, strength, StarFix};
pub use map::{NoMap, PartialMap, SmearMap};
pub use measure::{measure_stars, StarMeasure};
pub use run::{StarCorrectionReport, StarCorrector};
pub(crate) use prepare::{learning_ranges, warmup_ranges, LEARN_STACKS};
pub(crate) use run::{CorrectionRun, WindowStars};

use crate::image_buf::{LinearImage, SkyMask};
use rayon::prelude::*;
use std::borrow::Cow;
use std::sync::OnceLock;

/// Radius and width of a star shape in pixels.
pub(crate) const R: usize = 22;
pub(crate) const N: usize = 2 * R + 1;
pub(crate) const AREA: usize = N * N;
/// The core of a star reaches this far, the wings start here.
pub(crate) const CORE_R: f32 = 4.0;
/// Width of a cell of the background and noise mesh.
const CELL: usize = 48;
/// Brightness from which a pixel may be clipped.
const NEAR_CLIP: f32 = 0.9;
/// Channel weights of the luminance.
const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

/// Distance of each pixel of a shape from its centre.
pub(crate) fn radii() -> &'static [f32; AREA] {
    static RADII: OnceLock<[f32; AREA]> = OnceLock::new();
    RADII.get_or_init(|| {
        std::array::from_fn(|i| ((i % N) as f32 - R as f32).hypot((i / N) as f32 - R as f32))
    })
}

/// 0 below `a`, 1 above `b`, smooth between.
pub(crate) fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The median; reorders `v`. 0 for an empty slice.
pub(crate) fn median(v: &mut [f32]) -> f32 {
    let n = v.len();
    if n == 0 {
        return 0.0;
    }
    let (low, mid, _) = v.select_nth_unstable_by(n / 2, f32::total_cmp);
    if n % 2 == 1 {
        *mid
    } else {
        0.5 * (*mid + low.iter().copied().fold(f32::MIN, f32::max))
    }
}

/// Median distance from the median, scaled to the sigma of normal noise.
pub(crate) fn mad(v: &mut [f32]) -> f32 {
    let m = median(v);
    v.iter_mut().for_each(|x| *x = (*x - m).abs());
    1.4826 * median(v)
}

/// The sky level under the stars: the median after cutting off the bright side three times.
fn sky_level(v: &mut [f32]) -> f32 {
    let mut n = v.len();
    let mut spread = Vec::with_capacity(n);
    for _ in 0..3 {
        let m = median(&mut v[..n]);
        spread.clear();
        spread.extend(v[..n].iter().map(|x| (x - m).abs()));
        let limit = m + 2.5 * 1.4826 * median(&mut spread);
        let mut kept = 0;
        for i in 0..n {
            if v[i] < limit {
                v.swap(i, kept);
                kept += 1;
            }
        }
        if kept == 0 {
            return m;
        }
        n = kept;
    }
    median(&mut v[..n])
}

/// Lanczos-4 weights for the samples -3..=4 around a point `t` (0..1) past sample 0.
pub(crate) fn lanczos(t: f32) -> [f32; 8] {
    let sinc = |x: f32| {
        let p = std::f32::consts::PI * x;
        if p.abs() < 1e-4 { 1.0 } else { p.sin() / p }
    };
    let mut w: [f32; 8] = std::array::from_fn(|k| {
        let d = k as f32 - 3.0 - t;
        if d.abs() < 4.0 { sinc(d) * sinc(d * 0.25) } else { 0.0 }
    });
    let sum: f32 = w.iter().sum();
    w.iter_mut().for_each(|v| *v /= sum);
    w
}

/// A slowly changing value over the frame, kept for cells of [`CELL`] pixels.
pub(crate) struct Mesh {
    cols: usize,
    rows: usize,
    values: Vec<f32>,
    /// The [`place`](Mesh::place) of each column.
    across: Vec<(usize, f32)>,
}

impl Mesh {
    /// `value` gives the value of a pixel, `measure` turns the sky samples of a cell into one.
    fn new(
        (w, h): (usize, usize),
        sky: &[bool],
        value: impl Fn(usize) -> f32 + Sync,
        measure: impl Fn(&mut [f32]) -> f32 + Sync,
    ) -> Self {
        let (cols, rows) = (w.div_ceil(CELL), h.div_ceil(CELL));
        let raw: Vec<Option<f32>> = (0..cols * rows)
            .into_par_iter()
            .map(|cell| {
                let (cy, cx) = (cell / cols * CELL, cell % cols * CELL);
                let mut v = Vec::with_capacity(CELL * CELL / 4);
                for y in (cy..(cy + CELL).min(h)).step_by(2) {
                    let row = y * w;
                    v.extend((row + cx..row + (cx + CELL).min(w)).step_by(2).filter(|i| sky[*i]).map(&value));
                }
                (v.len() > 150).then(|| measure(&mut v))
            })
            .collect();
        // A cell without sky takes the nearest cell that has some.
        let known: Vec<usize> = (0..raw.len()).filter(|i| raw[*i].is_some()).collect();
        let filled: Vec<f32> = (0..raw.len())
            .into_par_iter()
            .map(|i| {
                raw[i].unwrap_or_else(|| {
                    let far = |k: &usize| (k / cols).abs_diff(i / cols).pow(2) + (k % cols).abs_diff(i % cols).pow(2);
                    known.iter().min_by_key(|k| far(k)).and_then(|k| raw[*k]).unwrap_or(0.0)
                })
            })
            .collect();
        let values = (0..filled.len())
            .map(|i| {
                let mut near: [f32; 9] = std::array::from_fn(|k| {
                    let y = (i / cols + k / 3).saturating_sub(1).min(rows - 1);
                    let x = (i % cols + k % 3).saturating_sub(1).min(cols - 1);
                    filled[y * cols + x]
                });
                median(&mut near)
            })
            .collect();
        Mesh { cols, rows, values, across: (0..w).map(|x| Self::place(x, cols)).collect() }
    }

    /// Cell and share of the next one for a pixel.
    fn place(p: usize, cells: usize) -> (usize, f32) {
        let g = ((p as f32 + 0.5) / CELL as f32 - 0.5).clamp(0.0, (cells - 1) as f32);
        let i = (g as usize).min(cells.saturating_sub(2));
        (i, g - i as f32)
    }

    pub(crate) fn at(&self, x: usize, y: usize) -> f32 {
        let ((i, a), (j, b)) = (Self::place(x, self.cols), Self::place(y, self.rows));
        let (i2, j2) = ((i + 1).min(self.cols - 1), (j + 1).min(self.rows - 1));
        let v = |j: usize, i: usize| self.values[j * self.cols + i];
        (1.0 - b) * ((1.0 - a) * v(j, i) + a * v(j, i2)) + b * ((1.0 - a) * v(j2, i) + a * v(j2, i2))
    }

    /// The values along row `y`.
    pub(crate) fn row(&self, y: usize, out: &mut [f32]) {
        let (j, b) = Self::place(y, self.rows);
        let j2 = (j + 1).min(self.rows - 1);
        let line: Vec<f32> = (0..self.cols)
            .map(|i| (1.0 - b) * self.values[j * self.cols + i] + b * self.values[j2 * self.cols + i])
            .collect();
        for (o, &(i, a)) in out.iter_mut().zip(&self.across) {
            *o = (1.0 - a) * line[i] + a * line[(i + 1).min(self.cols - 1)];
        }
    }
}

/// A stack prepared for star work.
pub struct SkyFrame {
    pub(crate) w: usize,
    pub(crate) h: usize,
    pub(crate) rgb: [Vec<f32>; 3],
    /// Luminance above the sky background, 0 on the ground.
    pub(crate) light: Vec<f32>,
    pub(crate) sky: Vec<bool>,
    /// Sky at least 5 px away from the ground.
    pub(crate) inner: Vec<bool>,
    /// Sky background per colour.
    pub(crate) level: [Mesh; 3],
}

impl SkyFrame {
    /// Ground is where `mask` is below 0.70; without a mask everything is sky.
    pub fn new(img: &LinearImage, mask: Option<&SkyMask>) -> Self {
        let (w, h) = (img.width as usize, img.height as usize);
        let plane = |c: usize| -> Vec<f32> { img.data.par_iter().skip(c).step_by(3).map(|v| *v as f32 / 65535.0).collect() };
        let rgb = [plane(0), plane(1), plane(2)];
        let sky: Vec<bool> = match mask {
            Some(m) => {
                let m = if (m.width, m.height) == (img.width, img.height) {
                    Cow::Borrowed(m)
                } else {
                    Cow::Owned(m.resized(img.width, img.height))
                };
                m.alpha.par_iter().map(|a| *a >= 0.70).collect()
            }
            None => vec![true; w * h],
        };
        let inner = if sky.par_iter().all(|s| *s) { sky.clone() } else { shrink(&sky, w, h, 4) };
        let mut light: Vec<f32> =
            (0..w * h).into_par_iter().map(|i| (0..3).map(|c| LUMA[c] * rgb[c][i]).sum()).collect();
        let level = Mesh::new((w, h), &sky, |i| light[i], sky_level);
        light.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            let mut bg = vec![0.0; w];
            level.row(y, &mut bg);
            for (x, v) in row.iter_mut().enumerate() {
                *v = if sky[y * w + x] { *v - bg[x] } else { 0.0 };
            }
        });
        let level = [0, 1, 2].map(|c| Mesh::new((w, h), &sky, |i| rgb[c][i], sky_level));
        SkyFrame { w, h, rgb, light, sky, inner, level }
    }

    /// The brightest colour of a pixel.
    pub(crate) fn peak(&self, i: usize) -> f32 {
        self.rgb[0][i].max(self.rgb[1][i]).max(self.rgb[2][i])
    }

    /// Whether a pixel within `reach` (a square) may be clipped.
    pub(crate) fn clipped_near(&self, x: usize, y: usize, reach: usize) -> bool {
        (y.saturating_sub(reach)..(y + reach + 1).min(self.h)).any(|yy| {
            let row = yy * self.w;
            (row + x.saturating_sub(reach)..row + (x + reach + 1).min(self.w)).any(|i| self.peak(i) > NEAR_CLIP)
        })
    }
}

/// `sky` without the pixels that have ground within `reach` (a square). The frame border is not
/// ground.
fn shrink(sky: &[bool], w: usize, h: usize, reach: usize) -> Vec<bool> {
    let mut rows = vec![false; w * h];
    rows.par_chunks_mut(w).zip(sky.par_chunks(w)).for_each(|(out, line)| {
        for (x, o) in out.iter_mut().enumerate() {
            *o = line[x.saturating_sub(reach)..(x + reach + 1).min(w)].iter().all(|s| *s);
        }
    });
    let mut out = vec![true; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, line)| {
        for yy in y.saturating_sub(reach)..(y + reach + 1).min(h) {
            line.iter_mut().zip(&rows[yy * w..]).for_each(|(o, s)| *o &= *s);
        }
    });
    out
}

/// The surroundings of a point, resampled so that the point lies on the centre pixel.
pub(crate) fn cut(plane: &[f32], (w, h): (usize, usize), x: f32, y: f32, out: &mut [f32; AREA]) {
    let (fx, fy) = (x.floor(), y.floor());
    let (wx, wy) = (lanczos(x - fx), lanczos(y - fy));
    let (x0, y0) = (fx as isize - R as isize - 3, fy as isize - R as isize - 3);
    let mut lines = [[0.0f32; N]; N + 7];
    let mut src = [0.0f32; N + 7];
    for (j, line) in lines.iter_mut().enumerate() {
        let row = (y0 + j as isize).clamp(0, h as isize - 1) as usize * w;
        if x0 >= 0 && x0 as usize + N + 7 <= w {
            src.copy_from_slice(&plane[row + x0 as usize..row + x0 as usize + N + 7]);
        } else {
            for (i, s) in src.iter_mut().enumerate() {
                *s = plane[row + (x0 + i as isize).clamp(0, w as isize - 1) as usize];
            }
        }
        for (k, weight) in wx.iter().enumerate() {
            for (o, s) in line.iter_mut().zip(&src[k..]) {
                *o += weight * s;
            }
        }
    }
    out.fill(0.0);
    for (j, row) in out.as_chunks_mut::<N>().0.iter_mut().enumerate() {
        for (k, weight) in wy.iter().enumerate() {
            for (o, s) in row.iter_mut().zip(&lines[j + k]) {
                *o += weight * s;
            }
        }
    }
}

/// Gaussian blur with sigma 1.
pub(crate) fn blur(plane: &[f32], w: usize, h: usize) -> Vec<f32> {
    let k: [f32; 5] = std::array::from_fn(|i| (-((i * i) as f32) / 2.0).exp());
    let sum = k[0] + 2.0 * k[1..].iter().sum::<f32>();
    let k = k.map(|v| v / sum);
    let mut across = vec![0.0f32; w * h];
    across.par_chunks_mut(w).zip(plane.par_chunks(w)).for_each(|(out, line)| {
        let edge = |x: usize| {
            k[0] * line[x] + (1..5).map(|d| k[d] * (line[x.saturating_sub(d)] + line[(x + d).min(w - 1)])).sum::<f32>()
        };
        // Away from the border all pixels are done together, one distance after the other.
        let inner = 4..w.saturating_sub(4).max(4).min(w);
        if inner.is_empty() {
            out.iter_mut().enumerate().for_each(|(x, o)| *o = edge(x));
            return;
        }
        let middle = &mut out[inner.clone()];
        for (d, weight) in k.iter().enumerate().skip(1) {
            let (before, after) = (&line[4 - d..], &line[4 + d..]);
            middle.iter_mut().zip(before.iter().zip(after)).for_each(|(o, (a, b))| *o += weight * (a + b));
        }
        middle.iter_mut().zip(&line[4..]).for_each(|(o, v)| *o += k[0] * v);
        for x in (0..4).chain(inner.end..w) {
            out[x] = edge(x);
        }
    });
    let mut out = vec![0.0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, line)| {
        for dy in -4isize..=4 {
            let yy = (y as isize + dy).clamp(0, h as isize - 1) as usize;
            let weight = k[dy.unsigned_abs()];
            line.iter_mut().zip(&across[yy * w..]).for_each(|(o, s)| *o += weight * s);
        }
    });
    out
}
