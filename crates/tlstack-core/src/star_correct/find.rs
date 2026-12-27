//! Finds stars with the smeared shape they have in their region, the brightest first.

use super::draw::draw_stars;
use super::map::{Grid, SmearMap};
use super::{mad, radii, Mesh, SkyFrame, AREA, N, R};
use crate::kdtree::KdTree;
use rayon::prelude::*;
use std::collections::HashMap;

/// Signal to noise of the stars taken in each pass. The light of a pass is subtracted before the
/// next one, so that faint stars beside bright ones are seen.
const PASSES: [f32; 3] = [60.0, 15.0, 5.0];
/// Radius and width of the filters.
const FR: usize = 8;
const FN: usize = 2 * FR + 1;

/// One filter per region. It gives the light of a star of the region's shape on a level
/// background.
pub(crate) struct Filters {
    grid: Grid,
    weights: Vec<[f32; FN * FN]>,
}

impl Filters {
    pub(crate) fn new(map: &SmearMap, channel: usize) -> Self {
        let inside: Vec<usize> = (0..AREA).filter(|i| radii()[*i] < 9.0).collect();
        let weights = (0..map.cols * map.rows)
            .map(|k| {
                let p = map.region_shape(k, channel);
                let mean = inside.iter().map(|i| p[*i]).sum::<f32>() / inside.len() as f32;
                let power: f32 = inside.iter().map(|i| (p[*i] - mean) * p[*i]).sum();
                let mut f = [0.0; FN * FN];
                for i in &inside {
                    f[(i / N + FR - R) * FN + i % N + FR - R] = (p[*i] - mean) / power;
                }
                f
            })
            .collect();
        Filters { grid: map.grid, weights }
    }

    pub(crate) fn region(&self, x: usize, y: usize) -> usize {
        let col = ((x as f32 / self.grid.rw) as usize).min(self.grid.cols - 1);
        col + ((y as f32 / self.grid.rh) as usize).min(self.grid.rows - 1) * self.grid.cols
    }

    fn at(&self, plane: &[f32], (w, h): (usize, usize), x: usize, y: usize) -> f32 {
        let f = &self.weights[self.region(x, y)];
        let mut sum = 0.0;
        for (j, line) in f.as_chunks::<FN>().0.iter().enumerate() {
            let row = (y + j).saturating_sub(FR).min(h - 1) * w;
            for (i, weight) in line.iter().enumerate() {
                sum += weight * plane[row + (x + i).saturating_sub(FR).min(w - 1)];
            }
        }
        sum
    }

    /// The filtered value at a pixel, and the highest one within 4 px (a square).
    fn near(&self, plane: &[f32], (w, h): (usize, usize), x: usize, y: usize) -> (f32, f32) {
        let (left, right) = (x.saturating_sub(4), (x + 5).min(w));
        let (mut line, mut here, mut top) = ([0.0f32; 9], 0.0, f32::MIN);
        for yy in y.saturating_sub(4)..(y + 5).min(h) {
            let line = &mut line[..right - left];
            self.part(plane, (w, h), (left, yy), line);
            top = line.iter().copied().fold(top, f32::max);
            if yy == y {
                here = line[x - left];
            }
        }
        (here, top)
    }

    /// The filtered value between pixels.
    pub(crate) fn sample(&self, plane: &[f32], size: (usize, usize), x: f32, y: f32) -> f32 {
        let (x, y) = (x.clamp(0.0, (size.0 - 1) as f32), y.clamp(0.0, (size.1 - 1) as f32));
        let (i, j) = ((x as usize).min(size.0 - 2), (y as usize).min(size.1 - 2));
        let (a, b) = (x - i as f32, y - j as f32);
        let v = |i, j| self.at(plane, size, i, j);
        (1.0 - b) * ((1.0 - a) * v(i, j) + a * v(i + 1, j)) + b * ((1.0 - a) * v(i, j + 1) + a * v(i + 1, j + 1))
    }

    /// Makes `out` the whole plane filtered.
    fn whole(&self, plane: &[f32], (w, h): (usize, usize), out: &mut Vec<f32>) {
        if out.len() != w * h {
            *out = vec![0.0; w * h];
        }
        out.par_chunks_mut(w).enumerate().for_each(|(y, line)| self.part(plane, (w, h), (0, y), line));
    }

    /// The filtered values of the pixels from (`left`, `y`) on.
    fn part(&self, plane: &[f32], (w, h): (usize, usize), (left, y): (usize, usize), out: &mut [f32]) {
        out.fill(0.0);
        let end = left + out.len();
        let (inner, inner_end) = (left.max(FR), end.min(w - FR));
        let mut x0 = inner;
        while x0 < inner_end {
            let region = self.region(x0, y);
            let mut x1 = x0 + 1;
            while x1 < inner_end && self.region(x1, y) == region {
                x1 += 1;
            }
            for (j, weights) in self.weights[region].as_chunks::<FN>().0.iter().enumerate() {
                let row = (y + j).saturating_sub(FR).min(h - 1) * w;
                for (i, weight) in weights.iter().enumerate().filter(|(_, v)| **v != 0.0) {
                    let src = &plane[row + x0 + i - FR..row + x1 + i - FR];
                    out[x0 - left..x1 - left].iter_mut().zip(src).for_each(|(o, s)| *o += weight * s);
                }
            }
            x0 = x1;
        }
        for x in (left..end).filter(|x| *x < FR || *x >= w - FR) {
            out[x - left] = self.at(plane, (w, h), x, y);
        }
    }
}

/// A star with its light in luminance.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Found {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) flux: f32,
}

/// All stars above the noise, and the noise of their light.
pub(crate) fn find_stars(frame: &SkyFrame, map: &SmearMap) -> (Vec<Found>, Mesh) {
    let size = (frame.w, frame.h);
    let filters = Filters::new(map, 0);
    // Planes that are filled again in each pass.
    let (mut filtered, mut model, mut rest) = (Vec::new(), Vec::new(), Vec::new());
    filters.whole(&frame.light, size, &mut filtered);
    let noise = Mesh::new(size, &frame.sky, |i| filtered[i], mad);
    let tops: Vec<f32> =
        (0..map.cols * map.rows).map(|k| map.region_shape(k, 0).iter().copied().fold(0.0, f32::max)).collect();
    let mut stars: Vec<Found> = Vec::new();
    for (pass, least) in PASSES.into_iter().enumerate() {
        let mut new = peaks(frame, &filtered, &noise, least);
        if pass == 0 {
            keep_one_per_clipped_spot(frame, &filtered, &mut new);
        } else {
            let known = KdTree::new(stars.iter().map(|s| [s.x as f64, s.y as f64]).collect());
            new = new
                .into_par_iter()
                .filter(|&(x, y)| {
                    let v = filtered[y * frame.w + x];
                    let top = v * tops[filters.region(x, y)];
                    // What is left of a subtracted star is not a star. The last check costs most.
                    top > 0.5 * highest(&model, size, x, y, 2)
                        && known.nearest(&[x as f64, y as f64], 2.2).is_none()
                        && !frame.clipped_near(x, y, 13)
                        && {
                            let (here, around) = filters.near(&model, size, x, y);
                            v > 0.15 * here && v > 0.1 * around
                        }
                })
                .collect();
        }
        stars.extend(new.into_iter().map(|(x, y)| {
            let v = |dx: isize, dy: isize| {
                filtered[(y as isize + dy) as usize * frame.w + (x as isize + dx) as usize]
            };
            let top = |l: f32, m: f32, r: f32| (0.5 * (l - r) / (l - 2.0 * m + r - 1e-12)).clamp(-0.6, 0.6);
            Found {
                x: x as f32 + top(v(-1, 0), v(0, 0), v(1, 0)),
                y: y as f32 + top(v(0, -1), v(0, 0), v(0, 1)),
                flux: v(0, 0),
            }
        }));
        // The light of neighbours was in the first value; take it off.
        draw_found(&mut rest, size, map, 0, &stars);
        subtract_from(frame, &frame.light, &mut rest);
        stars.par_iter_mut().for_each(|s| s.flux = (s.flux + 0.8 * filters.sample(&rest, size, s.x, s.y)).max(0.0));
        if pass + 1 < PASSES.len() {
            draw_found(&mut model, size, map, 0, &stars);
            rest.par_iter_mut()
                .zip(&model)
                .zip(&frame.light)
                .zip(&frame.sky)
                .for_each(|(((r, m), p), sky)| *r = if *sky { p - m } else { 0.0 });
            filters.whole(&rest, size, &mut filtered);
        }
    }
    (stars, noise)
}

/// Makes `out` a picture of `stars` with the shape they have in a colour.
pub(crate) fn draw_found(out: &mut Vec<f32>, size: (usize, usize), map: &SmearMap, channel: usize, stars: &[Found]) {
    let at: Vec<(f32, f32)> = stars.iter().map(|s| (s.x, s.y)).collect();
    draw_stars(out, size, &at, |i, out| {
        map.shape_at(at[i].0, at[i].1, channel, out);
        out.iter_mut().for_each(|v| *v *= stars[i].flux);
    });
}

/// Turns `model` into what is left of `plane` without it, 0 on the ground.
pub(crate) fn subtract_from(frame: &SkyFrame, plane: &[f32], model: &mut [f32]) {
    model
        .par_iter_mut()
        .zip(plane)
        .zip(&frame.sky)
        .for_each(|((m, p), sky)| *m = if *sky { p - *m } else { 0.0 });
}

/// Highest value within `reach` pixels (a square).
fn highest(plane: &[f32], (w, h): (usize, usize), x: usize, y: usize, reach: usize) -> f32 {
    (y.saturating_sub(reach)..(y + reach + 1).min(h))
        .flat_map(|yy| &plane[yy * w + x.saturating_sub(reach)..yy * w + (x + reach + 1).min(w)])
        .copied()
        .fold(f32::MIN, f32::max)
}

/// Sky pixels that are the highest within 2 px and `least` times above the noise, row by row.
fn peaks(frame: &SkyFrame, plane: &[f32], noise: &Mesh, least: f32) -> Vec<(usize, usize)> {
    let (w, h) = (frame.w, frame.h);
    (3..h - 3)
        .into_par_iter()
        .flat_map_iter(|y| {
            (3..w - 3).filter_map(move |x| {
                let i = y * w + x;
                let v = plane[i];
                // Of equal neighbours, the first one counts.
                let top = v > 0.0
                    && frame.inner[i]
                    && plane[i + 1] <= v
                    && plane[i - 1] < v
                    && v > least * noise.at(x, y).max(1e-9)
                    && (y - 2..=y + 2).all(|yy| {
                        (x - 2..=x + 2).all(|xx| {
                            let k = yy * w + xx;
                            if k < i { plane[k] < v } else { plane[k] <= v }
                        })
                    });
                top.then_some((x, y))
            })
        })
        .collect()
}

/// A clipped star is flat on top and can have several peaks. Only the highest one stays.
fn keep_one_per_clipped_spot(frame: &SkyFrame, plane: &[f32], peaks: &mut Vec<(usize, usize)>) {
    let w = frame.w;
    let clipped = |i: usize| frame.sky[i] && frame.clipped_near(i % w, i / w, 1);
    let mut spot_of: HashMap<usize, usize> = HashMap::new();
    let mut best: Vec<(usize, usize)> = Vec::new();
    let mut alone = Vec::new();
    for &(x, y) in peaks.iter() {
        let start = y * w + x;
        if !clipped(start) {
            alone.push((x, y));
            continue;
        }
        let spot = *spot_of.get(&start).unwrap_or(&best.len());
        if spot == best.len() {
            best.push((x, y));
            let mut open = vec![start];
            spot_of.insert(start, spot);
            while let Some(i) = open.pop() {
                let (x, y) = (i % w, i / w);
                let next = [(x > 0, i.wrapping_sub(1)), (x + 1 < w, i + 1), (y > 0, i.wrapping_sub(w)), (y + 1 < frame.h, i + w)];
                for (_, n) in next.into_iter().filter(|(inside, _)| *inside) {
                    if !spot_of.contains_key(&n) && clipped(n) {
                        spot_of.insert(n, spot);
                        open.push(n);
                    }
                }
            }
        } else if plane[start] > plane[best[spot].1 * w + best[spot].0] {
            best[spot] = (x, y);
        }
    }
    alone.extend(best);
    *peaks = alone;
}
