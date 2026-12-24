//! The smear map: what a point of light looks like in each region of the frame.

use super::{blur, cut, mad, median, radii, smooth, Mesh, SkyFrame, AREA, CORE_R, N, R};
use crate::kdtree::KdTree;
use rayon::prelude::*;
use std::fmt;

/// Shorter sides than this are not split into regions.
const MIN_SIDE: usize = 840;
/// Good stars wanted, needed and used at most per region.
const WANTED: usize = 25;
const NEEDED: usize = 8;
const MOST: usize = 80;
/// Light is counted within this radius.
pub(crate) const LIGHT_R: f32 = 12.0;
/// Luminance, red, green, blue.
const CHANNELS: usize = 4;

/// Why there is no usable map. The text is shown to the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoMap {
    FrameTooSmall,
    TooFewStars,
    MapsDisagree,
    NothingSmeared,
}

impl fmt::Display for NoMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            NoMap::FrameTooSmall => "the frame is too small to learn the lens smear",
            NoMap::TooFewStars => "too few stars to learn the lens smear",
            NoMap::MapsDisagree => "the lens smear changes too much during the sequence",
            NoMap::NothingSmeared => "no part of the frame has clearly worse stars than the rest",
        })
    }
}

/// The regions a frame is divided into.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Grid {
    pub(crate) cols: usize,
    pub(crate) rows: usize,
    /// Size of one region.
    pub(crate) rw: f32,
    pub(crate) rh: f32,
}

impl Grid {
    fn new(w: usize, h: usize) -> Self {
        let count = |side: usize| ((side as f32 / 336.0).round() as usize).clamp(3, 18);
        let (cols, rows) = (count(w), count(h));
        Grid { cols, rows, rw: w as f32 / cols as f32, rh: h as f32 / rows as f32 }
    }

    fn len(&self) -> usize {
        self.cols * self.rows
    }

    /// The four regions around a point, and how much each counts there.
    pub(crate) fn around(&self, x: f32, y: f32) -> [(usize, f32); 4] {
        let split = |p: f32, size: f32, n: usize| {
            let g = (p / size - 0.5).clamp(0.0, (n - 1) as f32);
            let i = (g as usize).min(n - 2);
            (i, g - i as f32)
        };
        let ((i, a), (j, b)) = (split(x, self.rw, self.cols), split(y, self.rh, self.rows));
        let at = j * self.cols + i;
        [
            (at, (1.0 - a) * (1.0 - b)),
            (at + 1, a * (1.0 - b)),
            (at + self.cols, (1.0 - a) * b),
            (at + self.cols + 1, a * b),
        ]
    }
}

/// The smear seen in one stack.
pub struct PartialMap {
    grid: Grid,
    too_small: bool,
    /// Regions that contain sky.
    sky_regions: usize,
    /// Good stars per region; 0 where nothing was learned.
    stars: Vec<usize>,
    /// Four shapes per region: luminance, red, green, blue.
    shapes: Vec<f32>,
    /// The mean shape of the sharpest regions.
    sharp: Vec<f32>,
}

impl PartialMap {
    pub fn learn(frame: &SkyFrame) -> Self {
        let grid = Grid::new(frame.w, frame.h);
        let mut map = PartialMap {
            grid,
            too_small: frame.w.min(frame.h) < MIN_SIDE,
            sky_regions: 0,
            stars: vec![0; grid.len()],
            shapes: vec![0.0; grid.len() * CHANNELS * AREA],
            sharp: Vec::new(),
        };
        if map.too_small {
            return map;
        }
        map.sky_regions = (0..grid.len()).filter(|k| has_sky(frame, &grid, *k)).count();
        let good = good_stars(frame);
        let learned: Vec<Option<(usize, Vec<f32>)>> =
            (0..grid.len()).into_par_iter().map(|k| learn_region(frame, &grid, k, &good)).collect();

        let mut have: Vec<(f32, usize)> = learned
            .iter()
            .enumerate()
            .filter_map(|(k, r)| r.as_ref().map(|(_, shapes)| (half_light_radius(&shapes[..AREA]), k)))
            .collect();
        if have.is_empty() {
            return map;
        }
        have.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        have.truncate((have.len() / 10).max(2));
        let mut sharp = vec![0.0f32; AREA];
        for (_, k) in &have {
            let (_, shapes) = learned[*k].as_ref().expect("only learned regions are listed");
            sharp.iter_mut().zip(shapes).for_each(|(s, v)| *s += v);
        }
        clean(&mut sharp);
        map.sharp = (0..AREA).map(|i| 0.5 * (sharp[i] + sharp[AREA - 1 - i])).collect();

        // All regions on the same centre, so that shapes of neighbours can be mixed.
        let sharp = &map.sharp;
        map.shapes.par_chunks_mut(CHANNELS * AREA).zip(&learned).for_each(|(out, region)| {
            let Some((_, shapes)) = region else { return };
            let mut moved = [0.0f32; AREA];
            let (mut x, mut y) = (R as f32, R as f32);
            for _ in 0..4 {
                cut(&shapes[..AREA], (N, N), x, y, &mut moved);
                let (dx, dy) = best_shift(&moved, sharp);
                x += dx;
                y += dy;
            }
            for (o, shape) in out.as_chunks_mut::<AREA>().0.iter_mut().zip(shapes.as_chunks::<AREA>().0) {
                cut(shape, (N, N), x, y, &mut moved);
                clean(&mut moved);
                o.copy_from_slice(&moved);
            }
        });
        for (n, region) in map.stars.iter_mut().zip(&learned) {
            *n = region.as_ref().map_or(0, |(n, _)| *n);
        }
        map
    }

    fn enough(&self) -> bool {
        !self.too_small && 2 * self.stars.iter().filter(|n| **n > 0).count() >= self.sky_regions.max(1)
    }

    /// Good stars and luminance shape of a region, for the comparison with the test script.
    #[doc(hidden)]
    pub fn region(&self, row: usize, col: usize) -> (usize, &[f32]) {
        let k = row * self.grid.cols + col;
        (self.stars[k], &self.shapes[k * CHANNELS * AREA..][..AREA])
    }
}

/// How the lens smears stars, for the whole frame.
#[derive(Debug)]
pub struct SmearMap {
    pub cols: usize,
    pub rows: usize,
    pub(crate) grid: Grid,
    shapes: Vec<f32>,
    target: Vec<f32>,
    /// Share of the light that is not where a sharp star has it, per region.
    smear: Vec<f32>,
}

impl SmearMap {
    /// The mean of the maps of several stacks of one sequence.
    pub fn merge(parts: &[PartialMap]) -> Result<Self, NoMap> {
        if parts.iter().any(|p| p.too_small) {
            return Err(NoMap::FrameTooSmall);
        }
        let parts: Vec<&PartialMap> = parts.iter().filter(|p| p.enough()).collect();
        let Some(first) = parts.first() else {
            return Err(NoMap::TooFewStars);
        };
        let grid = first.grid;
        let block = CHANNELS * AREA;
        let mut shapes = vec![0.0f32; grid.len() * block];
        let mut sharp = vec![0.0f32; AREA];
        for part in &parts {
            debug_assert_eq!(part.grid, grid);
            sharp.iter_mut().zip(&part.sharp).for_each(|(s, v)| *s += v);
            for (k, n) in part.stars.iter().enumerate() {
                let weight = (*n).min(MOST) as f32;
                let sum = &mut shapes[k * block..(k + 1) * block];
                sum.iter_mut().zip(&part.shapes[k * block..]).for_each(|(s, v)| *s += weight * v);
            }
        }
        quiet(&mut sharp);
        let known: Vec<usize> = (0..grid.len()).filter(|k| parts.iter().any(|p| p.stars[*k] > 0)).collect();
        shapes.par_chunks_mut(block).enumerate().for_each(|(k, region)| {
            if known.binary_search(&k).is_ok() {
                region.as_chunks_mut::<AREA>().0.iter_mut().for_each(|shape| quiet(shape));
            }
        });

        let half_difference = |a: &[f32], b: &[f32]| -> f32 {
            0.5 * (0..AREA).filter(|i| radii()[*i] < 18.0).map(|i| (a[i] - b[i]).abs()).sum::<f32>()
        };
        let mut apart: Vec<f32> = parts
            .iter()
            .flat_map(|p| known.iter().filter(|k| p.stars[**k] > 0).map(move |k| (p, *k)))
            .map(|(p, k)| half_difference(&p.shapes[k * block..][..AREA], &shapes[k * block..][..AREA]))
            .collect();
        if parts.len() > 1 && median(&mut apart) > 0.15 {
            return Err(NoMap::MapsDisagree);
        }

        // A region without enough stars looks like the nearest one that has them.
        for k in (0..grid.len()).filter(|k| known.binary_search(k).is_err()) {
            let far = |o: &usize| {
                (o / grid.cols).abs_diff(k / grid.cols) + (o % grid.cols).abs_diff(k % grid.cols)
            };
            let from = *known.iter().min_by_key(|o| far(o)).expect("a usable part has regions");
            shapes.copy_within(from * block..(from + 1) * block, k * block);
        }
        let smear: Vec<f32> =
            (0..grid.len()).map(|k| half_difference(&shapes[k * block..][..AREA], &sharp)).collect();
        if smear.iter().all(|s| *s <= 0.10) {
            return Err(NoMap::NothingSmeared);
        }
        Ok(SmearMap { cols: grid.cols, rows: grid.rows, grid, shapes, target: round_shape(&sharp), smear })
    }

    /// The shape of a star in a region, centred, its light within 12 px adding up to 1.
    /// `channel` is 0 for luminance, then red, green, blue.
    pub fn shape(&self, row: usize, col: usize, channel: usize) -> &[f32] {
        self.region_shape(row * self.cols + col, channel)
    }

    pub(crate) fn region_shape(&self, region: usize, channel: usize) -> &[f32] {
        &self.shapes[(region * CHANNELS + channel) * AREA..][..AREA]
    }

    /// The round shape that corrected stars get.
    pub fn target(&self) -> &[f32] {
        &self.target
    }

    /// Share of a star's light (0..1) that the lens moves away from where it belongs.
    pub fn smear_at(&self, x: f32, y: f32) -> f32 {
        self.grid.around(x, y).iter().map(|(k, w)| w * self.smear[*k]).sum()
    }

    /// The shape at a point, mixed from the regions around it.
    pub(crate) fn shape_at(&self, x: f32, y: f32, channel: usize, out: &mut [f32; AREA]) {
        out.fill(0.0);
        for (k, w) in self.grid.around(x, y) {
            if w > 0.0 {
                out.iter_mut().zip(self.region_shape(k, channel)).for_each(|(o, v)| *o += w * v);
            }
        }
    }

    /// Light of the core and of the wings of the shape at a point.
    pub(crate) fn core_and_wings(&self, x: f32, y: f32, channel: usize) -> [f32; 2] {
        let mut shape = [0.0; AREA];
        self.shape_at(x, y, channel, &mut shape);
        let (mut core, mut wings) = (0.0, 0.0);
        for (v, r) in shape.iter().zip(radii()) {
            *(if *r < CORE_R { &mut core } else { &mut wings }) += v;
        }
        [core, wings]
    }

    /// A map from ready shapes (`[region][channel][pixel]`) and the sharp shape.
    #[doc(hidden)]
    pub fn from_raw(w: usize, h: usize, shapes: Vec<f32>, sharp: &[f32], smear: Vec<f32>) -> Self {
        let grid = Grid::new(w, h);
        assert_eq!(shapes.len(), grid.len() * CHANNELS * AREA);
        assert_eq!(smear.len(), grid.len());
        SmearMap { cols: grid.cols, rows: grid.rows, grid, shapes, target: round_shape(sharp), smear }
    }
}

/// Whether a tenth of a region is sky.
fn has_sky(frame: &SkyFrame, grid: &Grid, k: usize) -> bool {
    let (x0, y0) = ((k % grid.cols) as f32 * grid.rw, (k / grid.cols) as f32 * grid.rh);
    let (mut sky, mut all) = (0usize, 0usize);
    for y in (y0 as usize..((y0 + grid.rh) as usize).min(frame.h)).step_by(8) {
        for x in (x0 as usize..((x0 + grid.rw) as usize).min(frame.w)).step_by(8) {
            all += 1;
            sky += usize::from(frame.sky[y * frame.w + x]);
        }
    }
    10 * sky >= all
}

/// Pixels with a star that is bright, not clipped, away from the ground and alone.
fn good_stars(frame: &SkyFrame) -> Vec<(usize, usize)> {
    let (w, h) = (frame.w, frame.h);
    let soft = blur(&frame.light, w, h);
    let noise = Mesh::new((w, h), &frame.sky, |i| soft[i], mad);
    let peaks: Vec<(usize, usize, f32)> = (2..h - 2)
        .into_par_iter()
        .flat_map_iter(|y| {
            let (soft, noise) = (&soft, &noise);
            (2..w - 2).filter_map(move |x| {
                let i = y * w + x;
                let v = soft[i];
                if v <= 0.0 || !frame.inner[i] {
                    return None;
                }
                let snr = v / noise.at(x, y).max(1e-9);
                let top = snr > 5.0
                    && (y - 2..=y + 2).all(|yy| soft[yy * w + x - 2..=yy * w + x + 2].iter().all(|o| *o <= v));
                top.then_some((x, y, snr))
            })
        })
        .collect();
    let tree = KdTree::new(peaks.iter().map(|p| [p.0 as f64, p.1 as f64]).collect());
    let edge = R + 2;
    peaks
        .par_iter()
        .enumerate()
        .filter(|(k, (x, y, snr))| {
            let (x, y) = (*x, *y);
            *snr > 45.0
                && x > edge
                && y > edge
                && x + edge + 1 < w
                && y + edge + 1 < h
                && !frame.clipped_near(x, y, 4)
                && (y - R..=y + R).step_by(4).all(|yy| (x - R..=x + R).step_by(4).all(|xx| frame.sky[yy * w + xx]))
                && tree
                    .within(&[x as f64, y as f64], 14.0)
                    .into_iter()
                    .all(|o| o == *k || peaks[o].2 < 0.12 * snr)
        })
        .map(|(_, (x, y, _))| (*x, *y))
        .collect()
}

/// Number of good stars and the four shapes of a region, from the stars in and around it.
fn learn_region(frame: &SkyFrame, grid: &Grid, k: usize, good: &[(usize, usize)]) -> Option<(usize, Vec<f32>)> {
    let (cx, cy) = ((k % grid.cols) as f32 + 0.5, (k / grid.cols) as f32 + 0.5);
    // Looking further than a quarter of a small frame would mix sharp and smeared stars.
    let furthest = (grid.cols.min(grid.rows) as f32 / 3.75).max(0.9);
    let reaches = [0.9f32, 1.3, 2.0, 3.2].map(|r| r.min(furthest));
    let mut near: Vec<(f32, usize)> = good
        .iter()
        .enumerate()
        .map(|(i, (x, y))| ((*x as f32 / grid.rw - cx).abs().max((*y as f32 / grid.rh - cy).abs()), i))
        .filter(|(d, _)| *d < reaches[3])
        .collect();
    near.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let within = |reach: f32| near.partition_point(|(d, _)| *d < reach);
    let n = reaches.map(within).into_iter().find(|n| *n >= WANTED).unwrap_or(near.len());
    if n < NEEDED {
        return None;
    }
    let mut at: Vec<(f32, f32)> =
        near[..n.min(MOST)].iter().map(|(_, i)| (good[*i].0 as f32, good[*i].1 as f32)).collect();
    let size = (frame.w, frame.h);
    // Stars of different brightness count the same: each is scaled to its own core.
    let typical = |plane: &[f32], at: &[(f32, f32)]| -> [f32; AREA] {
        let stamps: Vec<[f32; AREA]> = at
            .iter()
            .map(|(x, y)| {
                let mut s = [0.0; AREA];
                cut(plane, size, *x, *y, &mut s);
                let base = rim(&s);
                let core: f32 = (0..AREA).filter(|i| radii()[*i] < 5.0).map(|i| s[i] - base).sum();
                s.iter_mut().for_each(|v| *v = (*v - base) / core);
                s
            })
            .collect();
        let mut line = vec![0.0; stamps.len()];
        let mut out = std::array::from_fn(|i| {
            line.iter_mut().zip(&stamps).for_each(|(l, s)| *l = s[i]);
            median(&mut line)
        });
        clean(&mut out);
        out
    };
    let mut shape: [f32; AREA] = std::array::from_fn(|i| (-radii()[i].powi(2) / 4.5).exp());
    let mut stamp = [0.0; AREA];
    for _ in 0..4 {
        for (x, y) in &mut at {
            cut(&frame.light, size, *x, *y, &mut stamp);
            let (dx, dy) = best_shift(&stamp, &shape);
            *x += dx;
            *y += dy;
        }
        shape = typical(&frame.light, &at);
    }
    let mut shapes = shape.to_vec();
    for plane in &frame.rgb {
        shapes.extend(typical(plane, &at));
    }
    Some((n, shapes))
}

/// The level at the rim of a cut-out star.
fn rim(s: &[f32; AREA]) -> f32 {
    let mut v: Vec<f32> = (0..AREA).filter(|i| radii()[*i] > R as f32 - 3.5).map(|i| s[i]).collect();
    median(&mut v)
}

/// Take the rim level off a shape, fade it out towards the rim and scale its light to 1.
fn clean(p: &mut [f32]) {
    let mut outer: Vec<f32> = (0..AREA).filter(|i| radii()[*i] > R as f32 - 3.5).map(|i| p[i]).collect();
    let base = median(&mut outer);
    for (v, r) in p.iter_mut().zip(radii()) {
        *v = (*v - base) * ((R as f32 - r) / 3.0).clamp(0.0, 1.0);
    }
    scale(p);
}

fn scale(p: &mut [f32]) {
    let light: f32 = p.iter().zip(radii()).filter(|(_, r)| **r < LIGHT_R).map(|(v, _)| v).sum();
    p.iter_mut().for_each(|v| *v /= light);
}

/// Clean a mean shape and keep only the light that stands out of its own noise. The faint wings
/// are smoothed.
fn quiet(p: &mut [f32]) {
    clean(p);
    let k: Vec<f32> = (-5i32..=5).map(|d| (-(d * d) as f32 / (2.0 * 1.2 * 1.2)).exp()).collect();
    let sum: f32 = k.iter().sum();
    let pass = |src: &[f32], step: usize| -> Vec<f32> {
        (0..AREA)
            .map(|i| {
                let at = if step == 1 { i % N } else { i / N } as i32;
                k.iter()
                    .enumerate()
                    .map(|(j, w)| {
                        let to = (at + j as i32 - 5).clamp(0, N as i32 - 1);
                        w * src[(i as i32 + (to - at) * step as i32) as usize]
                    })
                    .sum::<f32>()
                    / sum
            })
            .collect()
    };
    let soft = pass(&pass(p, 1), N);
    let mut far: Vec<f32> = (0..AREA).filter(|i| (14.0..19.0).contains(&radii()[*i])).map(|i| soft[i]).collect();
    let noise = mad(&mut far).max(1e-9);
    for (i, v) in p.iter_mut().enumerate() {
        let r = radii()[i];
        let calm = smooth(3.0, 7.0, r);
        let keep = if r < 4.0 { 1.0 } else { smooth(1.5, 4.0, soft[i] / noise) };
        *v = ((1.0 - calm) * *v + calm * soft[i]) * keep;
    }
    scale(p);
}

/// The profile of `p` averaged over all directions, never rising outwards.
fn round_shape(p: &[f32]) -> Vec<f32> {
    let sample = |x: f32, y: f32| {
        let (x, y) = (x.clamp(0.0, (N - 1) as f32), y.clamp(0.0, (N - 1) as f32));
        let (i, j) = ((x as usize).min(N - 2), (y as usize).min(N - 2));
        let (a, b) = (x - i as f32, y - j as f32);
        let v = |j: usize, i: usize| p[j * N + i];
        (1.0 - b) * ((1.0 - a) * v(j, i) + a * v(j, i + 1)) + b * ((1.0 - a) * v(j + 1, i) + a * v(j + 1, i + 1))
    };
    const STEP: f32 = 0.25;
    let mut low = f32::MAX;
    let profile: Vec<f32> = (0..=4 * (R + 1))
        .map(|k| {
            let d = k as f32 * STEP;
            let mean = (0..72)
                .map(|a| (a as f32 / 72.0 * std::f32::consts::TAU).sin_cos())
                .map(|(s, c)| sample(R as f32 + d * c, R as f32 + d * s))
                .sum::<f32>()
                / 72.0;
            low = low.min(mean);
            low.max(0.0)
        })
        .collect();
    let mut out: Vec<f32> = radii()
        .iter()
        .map(|r| {
            if *r > 14.0 {
                return 0.0;
            }
            let (i, t) = ((r / STEP) as usize, (r / STEP).fract());
            (1.0 - t) * profile[i] + t * profile[i + 1]
        })
        .collect();
    scale(&mut out);
    out
}

/// How far `a` must be sampled further to lie on `t`, up to about 2 px.
fn best_shift(a: &[f32], t: &[f32]) -> (f32, f32) {
    let mut c = [[0.0f32; 5]; 5];
    for (j, line) in c.iter_mut().enumerate() {
        for (i, v) in line.iter_mut().enumerate() {
            *v = (2..N - 2)
                .map(|y| {
                    let (from, to) = ((y + j - 2) * N + i, y * N + 2);
                    a[from..from + N - 4].iter().zip(&t[to..to + N - 4]).map(|(a, t)| a * t).sum::<f32>()
                })
                .sum();
        }
    }
    let (mut j, mut i) = (0, 0);
    for y in 0..5 {
        for x in 0..5 {
            if c[y][x] > c[j][i] {
                (j, i) = (y, x);
            }
        }
    }
    let (j, i) = (j.clamp(1, 3), i.clamp(1, 3));
    let top = |l: f32, m: f32, r: f32| (0.5 * (l - r) / (l - 2.0 * m + r - 1e-12)).clamp(-0.7, 0.7);
    (
        i as f32 - 2.0 + top(c[j][i - 1], c[j][i], c[j][i + 1]),
        j as f32 - 2.0 + top(c[j - 1][i], c[j][i], c[j + 1][i]),
    )
}

/// Radius that holds half of the light within 12 px.
fn half_light_radius(p: &[f32]) -> f32 {
    let mut order: Vec<usize> = (0..AREA).filter(|i| radii()[*i] < LIGHT_R).collect();
    order.sort_by(|a, b| radii()[*a].total_cmp(&radii()[*b]).then(a.cmp(b)));
    let (mut sum, mut last) = (0.0, 0.0);
    for i in order {
        let (r, before) = (radii()[i], sum);
        sum += p[i];
        if sum >= 0.5 {
            return last + (r - last) * (0.5 - before) / (sum - before).max(1e-9);
        }
        last = r;
    }
    last
}

#[cfg(test)]
mod tests {
    use super::super::testsky::{side_coma, draw, random_stars, sky, Shape, TestSky};
    use super::*;
    use crate::image_buf::LinearImage;

    const W: u32 = 1344;
    const H: u32 = 1008;

    fn learn(images: &[&LinearImage]) -> Result<SmearMap, NoMap> {
        let parts: Vec<PartialMap> = images.iter().map(|i| PartialMap::learn(&SkyFrame::new(i, None))).collect();
        SmearMap::merge(&parts)
    }

    /// Half the summed difference, at the shift where it is smallest: the place of a shape within
    /// its grid is a matter of definition.
    fn difference(learned: &[f32], truth: &Shape) -> f32 {
        let apart = |x: f32, y: f32| {
            let t = truth.raster(x, y);
            0.5 * learned.iter().zip(&t).map(|(a, b)| (a - b).abs()).sum::<f32>()
        };
        let (mut x, mut y, mut best) = (0.0, 0.0, apart(0.0, 0.0));
        for step in [0.4, 0.2, 0.1, 0.05] {
            for _ in 0..4 {
                for (dx, dy) in [(step, 0.0), (-step, 0.0), (0.0, step), (0.0, -step)] {
                    let d = apart(x + dx, y + dy);
                    if d < best {
                        (x, y, best) = (x + dx, y + dy, d);
                    }
                }
            }
        }
        best
    }

    #[test]
    fn learned_shapes_match_the_true_smear() {
        let TestSky { image, .. } = sky(W, H, 1, side_coma);
        let map = learn(&[&image]).unwrap();
        assert_eq!((map.cols, map.rows), (4, 3));
        for row in 0..3 {
            for col in 0..4 {
                let truth = side_coma((col as f32 + 0.5) / 4.0, (row as f32 + 0.5) / 3.0);
                for channel in 0..4 {
                    let d = difference(map.shape(row, col, channel), &truth);
                    assert!(d < 0.10, "region {row},{col} channel {channel}: {d}");
                }
            }
        }
    }

    #[test]
    fn smear_is_low_on_the_sharp_side_and_high_on_the_other() {
        let map = learn(&[&sky(W, H, 2, |x, _| Shape::coma(0.9 * x.powf(1.5), 0.6)).image]).unwrap();
        let (sharp, smeared) = (map.smear_at(3.0, 504.0), map.smear_at(1340.0, 3.0));
        assert!(sharp < 0.10, "sharp side {sharp}");
        assert!(smeared > 0.30, "smeared side {smeared}");
    }

    #[test]
    fn portrait_and_unmasked_frames_learn_too() {
        let map = learn(&[&sky(H, W, 3, side_coma).image]).unwrap();
        assert_eq!((map.cols, map.rows), (3, 4));
    }

    #[test]
    fn poor_input_is_declined() {
        assert_eq!(learn(&[&sky(600, 400, 4, side_coma).image]).unwrap_err(), NoMap::FrameTooSmall);
        assert_eq!(learn(&[]).unwrap_err(), NoMap::TooFewStars);

        let few = draw(W, H, &random_stars(W, H, 40, 5), 5, side_coma);
        assert_eq!(learn(&[&few]).unwrap_err(), NoMap::TooFewStars);

        let one = sky(W, H, 6, |x, y| Shape::coma(0.75 * x.max(y), 0.0)).image;
        let other = sky(W, H, 7, |x, y| Shape::coma(0.75 * x.max(y), std::f32::consts::PI)).image;
        assert_eq!(learn(&[&one, &other]).unwrap_err(), NoMap::MapsDisagree);

        let trailed = sky(W, H, 8, |_, _| Shape::trail(6.0, 0.6)).image;
        assert_eq!(learn(&[&trailed]).unwrap_err(), NoMap::NothingSmeared);
    }

    #[test]
    fn a_cloudy_stack_does_not_spoil_the_map() {
        let good = sky(W, H, 9, side_coma).image;
        let cloudy = draw(W, H, &random_stars(W, H, 20, 10), 10, side_coma);
        assert!(learn(&[&cloudy, &good]).is_ok());
    }
}
