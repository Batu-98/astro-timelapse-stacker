//! Dehaze: removes the veil that haze and light pollution put over a frame.
//!
//! The haze model is `image = scene * (1 - v) + A * v`, with the haze colour `A` and the local
//! amount `v`. Both are estimated on a small grid of fixed size, so a preview proxy and the full
//! frame get the same correction, and then removed from every pixel at full resolution.
//!
//! `A` is measured on each frame alone: a change of the overall brightness then cancels out in
//! `grid / A` and does not turn into flicker.

use crate::astro::box_blur3;
use crate::image_buf::LinearImage;
use rayon::prelude::*;

/// Short edge of the estimation grid. The radii below are in cells of a grid of this size.
const GRID_SHORT_EDGE: usize = 252;
/// Short edge of the finer grid that keeps the haze of the sky off dark ground.
const LIMIT_SHORT_EDGE: usize = 1008;
/// Up to this slider position the strength equals the position and colours are free to change.
const KNEE: f32 = 0.55;
/// Share of the estimated haze removed at full slider. Removing all of it would leave the
/// weakest channel of the sky without light.
const MAX_STRENGTH: f32 = 0.85;
/// Share of the original colour mixed back at full slider, against a cyan sky.
const MAX_COLOUR_GUARD: f32 = 0.5;
/// Largest share of a pixel's light that may be taken for haze.
const MAX_VEIL: f32 = 0.9;
/// Frames whose haze is darker than this (linear, 0..1) are left alone.
const MIN_AIRLIGHT: f32 = 1e-5;

/// One value per grid cell, read between the cells.
struct Grid {
    width: usize,
    height: usize,
    cells: Vec<f32>,
}

/// Haze colour and local haze amount (`0..=1`) of one frame.
struct HazeMap {
    airlight: [f32; 3],
    amount: Grid,
    /// The most haze a place can have: the light in its weakest channel. Finer than `amount`,
    /// which would otherwise reach over a ridge and leave a black rim on it.
    limit: Grid,
}

/// Remove haze in place. `strength` is the slider position, `0..=100`; 0 changes nothing.
/// Uses rayon: call from inside the pipeline's bounded pool.
pub fn apply_dehaze(img: &mut LinearImage, strength: f32) {
    let slider = (strength / 100.0).clamp(0.0, 1.0);
    if slider.is_nan() || slider < 1e-5 || img.width == 0 || img.height == 0 {
        return;
    }
    let Some(map) = HazeMap::estimate(img) else {
        return;
    };
    let past_knee = ((slider - KNEE) / (1.0 - KNEE)).max(0.0);
    let w = slider.min(KNEE) + past_knee * (MAX_STRENGTH - KNEE);
    let guard = past_knee * MAX_COLOUR_GUARD;
    let (iw, ih) = (img.width as usize, img.height as usize);
    let haze = map.airlight.map(|a| a * 65535.0);
    let (amount_x, limit_x) = (map.amount.columns(iw), map.limit.columns(iw));
    img.data.par_chunks_mut(iw * 3).enumerate().for_each(|(y, row)| {
        let (amount, limit) = (map.amount.row(y, ih), map.limit.row(y, ih));
        for ((px, ax), lx) in row.chunks_mut(3).zip(&amount_x).zip(&limit_x) {
            let v = (w * between(&amount, ax).min(between(&limit, lx))).clamp(0.0, MAX_VEIL);
            let gain = 1.0 / (1.0 - v);
            let old = [px[0] as f32, px[1] as f32, px[2] as f32];
            let new = [0, 1, 2].map(|c| ((old[c] - haze[c] * v) * gain).max(0.0));
            // The new brightness in the old colour.
            let ratio = luma(new) / luma(old).max(1.0);
            for c in 0..3 {
                let p = new[c] + (old[c] * ratio - new[c]) * guard;
                px[c] = (p + 0.5).clamp(0.0, 65535.0) as u16;
            }
        }
    });
}

/// The two grid cells around pixel `i` of `n`, and how far it is towards the second one.
fn cell(i: usize, n: usize, cells: usize) -> (usize, usize, f32) {
    let f = ((i as f32 + 0.5) * cells as f32 / n as f32 - 0.5).clamp(0.0, (cells - 1) as f32);
    let i0 = f as usize;
    (i0, (i0 + 1).min(cells - 1), f - i0 as f32)
}

/// Value of a [`Grid::row`] at a column position.
#[inline]
fn between(row: &[f32], &(x0, x1, f): &(usize, usize, f32)) -> f32 {
    row[x0] + (row[x1] - row[x0]) * f
}

impl Grid {
    fn columns(&self, image_width: usize) -> Vec<(usize, usize, f32)> {
        (0..image_width).map(|x| cell(x, image_width, self.width)).collect()
    }

    /// The grid at the height of image row `y`.
    fn row(&self, y: usize, image_height: usize) -> Vec<f32> {
        let (y0, y1, f) = cell(y, image_height, self.height);
        let upper = &self.cells[y0 * self.width..][..self.width];
        let lower = &self.cells[y1 * self.width..][..self.width];
        upper.iter().zip(lower).map(|(a, b)| a + (b - a) * f).collect()
    }
}

/// Size of a grid with this short edge for an image; never finer than the image.
fn grid_size(w: usize, h: usize, short_edge: usize) -> (usize, usize) {
    let scale = (short_edge as f32 / w.min(h) as f32).min(1.0);
    let cells = |n: usize| ((n as f32 * scale).round() as usize).max(1);
    (cells(w), cells(h))
}

impl HazeMap {
    /// `None` for a frame without any light to take for haze.
    fn estimate(img: &LinearImage) -> Option<Self> {
        let (iw, ih) = (img.width as usize, img.height as usize);
        let (gw, gh) = grid_size(iw, ih, GRID_SHORT_EDGE);
        let radius = |cells: f32| -> usize {
            (cells * gw.min(gh) as f32 / GRID_SHORT_EDGE as f32).round().max(1.0) as usize
        };

        let grid = shrink(img, gw, gh);
        let planes: Vec<Vec<f32>> = (0..3).map(|c| median5(&grid[c], gw, gh)).collect();
        let measured = airlight(&planes, gw, gh, radius(5.5))?;
        let grey = luma(measured);
        // The floor keeps a channel without light from dividing by zero.
        let airlight = measured.map(|a| a.max(grey * 0.01));

        let mut lowest = vec![0.0f32; gw * gh];
        let mut guide = vec![0.0f32; gw * gh];
        for i in 0..gw * gh {
            let r = [0, 1, 2].map(|c| planes[c][i] / airlight[c]);
            lowest[i] = r[0].min(r[1]).min(r[2]);
            guide[i] = (r[0] + r[1] + r[2]) / 3.0;
        }
        let dark = local_min(&lowest, gw, gh, radius(2.0));
        let mut amount = guided(&guide, &dark, gw, gh, radius(6.0));
        for (a, &l) in amount.iter_mut().zip(&lowest) {
            // Never more haze than there is light in the weakest channel.
            *a = a.min(l).clamp(0.0, 1.0);
        }
        let (lw, lh) = grid_size(iw, ih, LIMIT_SHORT_EDGE);
        let [r, g, b] = shrink(img, lw, lh);
        let limit = (0..lw * lh)
            .map(|i| (r[i] / airlight[0]).min(g[i] / airlight[1]).min(b[i] / airlight[2]))
            .collect();
        Some(Self {
            airlight,
            amount: Grid {
                width: gw,
                height: gh,
                cells: amount,
            },
            limit: Grid {
                width: lw,
                height: lh,
                cells: limit,
            },
        })
    }
}

fn luma(rgb: [f32; 3]) -> f32 {
    0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]
}

/// For each of `cells` cells: the source pixels it covers, with the covered share of each.
fn coverage(n: usize, cells: usize) -> Vec<Vec<(usize, f32)>> {
    let step = n as f64 / cells as f64;
    (0..cells)
        .map(|c| {
            let (from, to) = (c as f64 * step, (c + 1) as f64 * step);
            (from as usize..(to.ceil() as usize).min(n))
                .map(|i| {
                    let share = to.min((i + 1) as f64) - from.max(i as f64);
                    (i, (share.max(0.0) / step) as f32)
                })
                .collect()
        })
        .collect()
}

/// Area average of `img` on a `gw` x `gh` grid, one plane per channel, linear 0..1.
fn shrink(img: &LinearImage, gw: usize, gh: usize) -> [Vec<f32>; 3] {
    let iw = img.width as usize;
    let columns = coverage(iw, gw);
    let rows = coverage(img.height as usize, gh);
    let cells: Vec<[f32; 3]> = rows
        .par_iter()
        .flat_map_iter(|row| {
            let mut out = vec![[0.0f32; 3]; gw];
            for &(y, wy) in row {
                let line = &img.data[y * iw * 3..(y + 1) * iw * 3];
                for (o, column) in out.iter_mut().zip(&columns) {
                    for &(x, wx) in column {
                        let k = wx * wy / 65535.0;
                        for c in 0..3 {
                            o[c] += line[x * 3 + c] as f32 * k;
                        }
                    }
                }
            }
            out
        })
        .collect();
    [0, 1, 2].map(|c| cells.iter().map(|p| p[c]).collect())
}

/// 5x5 median: takes stars out of the grid while keeping edges.
fn median5(plane: &[f32], w: usize, h: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, o) in row.iter_mut().enumerate() {
            let mut v = [0.0f32; 25];
            for (i, slot) in v.iter_mut().enumerate() {
                let sx = (x + i % 5).saturating_sub(2).min(w - 1);
                let sy = (y + i / 5).saturating_sub(2).min(h - 1);
                *slot = plane[sy * w + sx];
            }
            *o = *v.select_nth_unstable_by(12, f32::total_cmp).1;
        }
    });
    out
}

/// Mean colour of the brightest 1% of the blurred grid.
fn airlight(planes: &[Vec<f32>], w: usize, h: usize, radius: usize) -> Option<[f32; 3]> {
    let blurred: Vec<Vec<f32>> = planes
        .iter()
        .map(|p| {
            let mut b = p.clone();
            box_blur3(&mut b, w, h, radius);
            b
        })
        .collect();
    let mut order: Vec<(f32, usize)> = (0..w * h)
        .map(|i| (luma([blurred[0][i], blurred[1][i], blurred[2][i]]), i))
        .collect();
    let n = (order.len() / 100).max(1);
    order.select_nth_unstable_by(n - 1, |a, b| b.0.total_cmp(&a.0));
    let mut sum = [0.0f64; 3];
    for &(_, i) in &order[..n] {
        for c in 0..3 {
            sum[c] += blurred[c][i] as f64;
        }
    }
    let mean = sum.map(|s| (s / n as f64) as f32);
    (luma(mean) > MIN_AIRLIGHT).then_some(mean)
}

/// Smallest value within `r` cells (square window).
fn local_min(plane: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let mut rows = vec![0.0f32; w * h];
    rows.par_chunks_mut(w).zip(plane.par_chunks(w)).for_each(|(out, line)| {
        for (x, o) in out.iter_mut().enumerate() {
            let window = &line[x.saturating_sub(r)..(x + r + 1).min(w)];
            *o = window.iter().copied().fold(f32::INFINITY, f32::min);
        }
    });
    let mut out = vec![0.0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, line)| {
        for (x, o) in line.iter_mut().enumerate() {
            *o = (y.saturating_sub(r)..(y + r + 1).min(h))
                .map(|sy| rows[sy * w + x])
                .fold(f32::INFINITY, f32::min);
        }
    });
    out
}

/// Guided filter: smooths `src` but keeps the edges of `guide`.
fn guided(guide: &[f32], src: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    const EPS: f32 = 2e-3;
    let mean = |mut p: Vec<f32>| -> Vec<f32> {
        box_blur3(&mut p, w, h, r);
        p
    };
    let product = |a: &[f32], b: &[f32]| -> Vec<f32> { a.iter().zip(b).map(|(x, y)| x * y).collect() };
    let (mg, ms) = (mean(guide.to_vec()), mean(src.to_vec()));
    let (mgg, mgs) = (mean(product(guide, guide)), mean(product(guide, src)));
    let (mut a, mut b) = (vec![0.0f32; w * h], vec![0.0f32; w * h]);
    for i in 0..w * h {
        let variance = (mgg[i] - mg[i] * mg[i]).max(0.0);
        a[i] = (mgs[i] - mg[i] * ms[i]) / (variance + EPS);
        b[i] = ms[i] - a[i] * mg[i];
    }
    let (a, b) = (mean(a), mean(b));
    (0..w * h).map(|i| a[i] * guide[i] + b[i]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const HAZE: [f32; 3] = [0.08, 0.042, 0.024];

    /// Night scene: haze that grows towards the horizon, a faint band and dark ground.
    fn hazy(w: u32, h: u32) -> LinearImage {
        let mut img = LinearImage::new_zeroed(w, h);
        for y in 0..h {
            for x in 0..w {
                let (fx, fy) = ((x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32);
                let rgb = if fy > 0.85 {
                    [0.002, 0.002, 0.002]
                } else {
                    let v = 0.3 + 0.7 * (fy / 0.85).powi(2);
                    let band = 0.012 * (-((fx - 0.4) / 0.08).powi(2)).exp();
                    HAZE.map(|a| a * v + (0.004 + band) * (1.0 - v))
                };
                img.set_rgb_f32(x, y, rgb);
            }
        }
        img
    }

    fn at(img: &LinearImage, fx: f32, fy: f32) -> [f32; 3] {
        let (x, y) = ((img.width as f32 * fx) as usize, (img.height as f32 * fy) as usize);
        let i = (y * img.width as usize + x) * 3;
        [0, 1, 2].map(|c| img.data[i + c] as f32 / 65535.0)
    }

    #[test]
    fn zero_strength_and_dark_or_tiny_frames_are_left_alone() {
        let src = hazy(300, 200);
        for s in [0.0, -20.0, f32::NAN] {
            let mut img = src.clone();
            apply_dehaze(&mut img, s);
            assert!(img.data == src.data, "strength {s}");
        }
        let mut black = LinearImage::new_zeroed(64, 48);
        apply_dehaze(&mut black, 100.0);
        assert!(black.data.iter().all(|&v| v == 0));
        for (w, h) in [(1, 1), (1, 40), (7, 3)] {
            let mut tiny = hazy(w, h);
            apply_dehaze(&mut tiny, 100.0);
        }
    }

    #[test]
    fn haze_goes_and_contrast_rises() {
        let src = hazy(600, 400);
        let mut img = src.clone();
        apply_dehaze(&mut img, 55.0);
        let ratio = |i: &LinearImage| at(i, 0.4, 0.2)[1] / at(i, 0.8, 0.2)[1];
        assert!(at(&img, 0.8, 0.2)[0] < 0.75 * at(&src, 0.8, 0.2)[0], "the sky gets darker");
        assert!(ratio(&img) > 1.1 * ratio(&src), "{} {}", ratio(&img), ratio(&src));
    }

    #[test]
    fn full_strength_keeps_light_in_every_channel() {
        let mut img = hazy(600, 400);
        apply_dehaze(&mut img, 100.0);
        for fx in [0.1, 0.4, 0.8] {
            for fy in [0.1, 0.4, 0.7] {
                let p = at(&img, fx, fy);
                assert!(p.iter().all(|&v| v > 0.0005), "({fx}, {fy}): {p:?}");
            }
        }
    }

    #[test]
    fn ground_has_no_dark_rim_below_the_sky() {
        // Large, so that a cell of the coarse grid spans several pixels.
        let mut img = LinearImage::new_zeroed(2400, 1600);
        for y in 0..1600 {
            for x in 0..2400 {
                let k = if y < 1200 { 0.9 } else { 0.25 };
                img.set_rgb_f32(x, y, HAZE.map(|a| a * k));
            }
        }
        apply_dehaze(&mut img, 55.0);
        let green = |y: usize| img.data[(y * 2400 + 1200) * 3 + 1] as f32;
        let ground = green(1500);
        // The two cells of the finer grid at the edge itself are left out.
        for y in 1204..1500 {
            assert!(green(y) > 0.8 * ground, "row {y}: {} against {ground}", green(y));
        }
    }

    #[test]
    fn a_star_does_not_change_the_sky_around_it() {
        let src = hazy(1200, 800);
        let mut with_star = src.clone();
        for y in 200..204 {
            for x in 600..604 {
                with_star.set_rgb_f32(x, y, [0.9, 0.9, 0.9]);
            }
        }
        let (mut a, mut b) = (src, with_star);
        apply_dehaze(&mut a, 70.0);
        apply_dehaze(&mut b, 70.0);
        for (x, y) in [(590u32, 202u32), (612, 202), (602, 190), (602, 215)] {
            let i = ((y * a.width + x) * 3) as usize;
            for c in 0..3 {
                let (p, q) = (a.data[i + c] as i32, b.data[i + c] as i32);
                assert!((p - q).abs() <= 20, "({x}, {y}): {p} {q}");
            }
        }
    }

    #[test]
    fn a_brighter_frame_gets_the_same_correction() {
        let src = hazy(450, 300);
        let mut brighter = src.clone();
        brighter.data.iter_mut().for_each(|v| *v = (*v as f32 * 1.5).round() as u16);
        let (mut a, mut b) = (src, brighter);
        apply_dehaze(&mut a, 60.0);
        apply_dehaze(&mut b, 60.0);
        for (p, q) in a.data.iter().zip(&b.data) {
            assert!((*p as f32 * 1.5 - *q as f32).abs() <= 6.0, "{p} {q}");
        }
    }

    #[test]
    fn small_and_large_pictures_look_the_same() {
        let (mut small, mut large) = (hazy(600, 400), hazy(2400, 1600));
        apply_dehaze(&mut small, 60.0);
        apply_dehaze(&mut large, 60.0);
        for fx in [0.1, 0.4, 0.9] {
            for fy in [0.1, 0.5, 0.75, 0.95] {
                let (p, q) = (at(&small, fx, fy), at(&large, fx, fy));
                for c in 0..3 {
                    assert!((p[c] - q[c]).abs() < 0.0012, "({fx}, {fy}): {p:?} {q:?}");
                }
            }
        }
    }

    #[test]
    fn turning_the_picture_does_not_change_the_result() {
        // The preview develops the turned proxy, the export develops before turning.
        let turn = |i: &LinearImage| {
            let mut out = LinearImage::new_zeroed(i.height, i.width);
            for y in 0..i.height {
                for x in 0..i.width {
                    let s = ((y * i.width + x) * 3) as usize;
                    let d = ((x * i.height + (i.height - 1 - y)) * 3) as usize;
                    out.data[d..d + 3].copy_from_slice(&i.data[s..s + 3]);
                }
            }
            out
        };
        let src = hazy(701, 467);
        let mut before = src.clone();
        apply_dehaze(&mut before, 70.0);
        let mut after = turn(&src);
        apply_dehaze(&mut after, 70.0);
        for (p, q) in turn(&before).data.iter().zip(&after.data) {
            assert!(p.abs_diff(*q) <= 2, "{p} {q}");
        }
    }
}
