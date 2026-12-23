use crate::calibration::fast_median;
use crate::image_buf::{LinearImage, SkyMask};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

/// Detected star with sub-pixel centroid and photometry metadata.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Star {
    pub x: f32,
    pub y: f32,
    pub flux: f32,
    pub peak: f32,
    pub snr: f32,
}

/// Tunable parameters for star detection.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct StarDetectConfig {
    /// Detection threshold in multiples of background MAD noise sigma (default: 5.0).
    pub threshold_sigma: f32,
    /// Maximum number of uniformly distributed stars to retain (default: 400).
    pub max_stars: usize,
    /// Minimum sky mask alpha required for a pixel to be considered sky (default: 0.7).
    pub min_mask_alpha: f32,
}

impl Default for StarDetectConfig {
    fn default() -> Self {
        Self {
            threshold_sigma: 5.0,
            max_stars: 400,
            min_mask_alpha: 0.7,
        }
    }
}

/// Detect stars with sub-pixel centroid accuracy inside the sky region.
/// Uses coarse-grid local background estimation so light pollution gradients and Milky Way
/// core brightness do not suppress faint stars or bias centroids.
pub fn detect_stars(
    image: &LinearImage,
    mask: Option<&SkyMask>,
    cfg: &StarDetectConfig,
) -> Vec<Star> {
    detect(image, mask, cfg, false)
}

/// [`detect_stars`] with the noise of each part of the picture where that is lower than the
/// noise of the whole. Milky Way grain then no longer hides faint stars in calm corners.
pub(crate) fn detect_stars_local_noise(
    image: &LinearImage,
    mask: Option<&SkyMask>,
    cfg: &StarDetectConfig,
) -> Vec<Star> {
    detect(image, mask, cfg, true)
}

fn detect(
    image: &LinearImage,
    mask: Option<&SkyMask>,
    cfg: &StarDetectConfig,
    local_noise: bool,
) -> Vec<Star> {
    let w = image.width as usize;
    let h = image.height as usize;
    if w < 16 || h < 16 {
        return Vec::new();
    }

    // Ensure any provided mask matches image dimensions so mismatched masks never panic.
    let resized_mask = mask.and_then(|m| {
        if m.width != image.width || m.height != image.height {
            Some(m.resized(image.width, image.height))
        } else {
            None
        }
    });
    let mask = resized_mask.as_ref().or(mask);

    // 1. Compute linear luminance in parallel
    let mut luma = vec![0.0f32; w * h];
    const INV: f32 = 1.0 / 65535.0;
    luma.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let base = y * w * 3;
        for (x, pixel) in row.iter_mut().enumerate().take(w) {
            let i = base + x * 3;
            let r = image.data[i] as f32 * INV;
            let g = image.data[i + 1] as f32 * INV;
            let b = image.data[i + 2] as f32 * INV;
            *pixel = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        }
    });

    // 2. Coarse-grid local background (cell size ~32..64 px)
    let cell = (w.min(h) / 24).clamp(16, 64);
    let gx = w.div_ceil(cell);
    let gy = h.div_ceil(cell);
    let mut bg_grid = vec![0.0f32; gx * gy];

    bg_grid
        .par_iter_mut()
        .enumerate()
        .for_each(|(ci, bg_out)| {
            let cy = ci / gx;
            let cx = ci % gx;
            let x0 = cx * cell;
            let y0 = cy * cell;
            let x1 = (x0 + cell).min(w);
            let y1 = (y0 + cell).min(h);
            let mut samples = Vec::with_capacity(((x1 - x0) * (y1 - y0)) / 4 + 1);
            for y in (y0..y1).step_by(2) {
                let row = y * w;
                for x in (x0..x1).step_by(2) {
                    if let Some(m) = mask {
                        if m.alpha[row + x] < cfg.min_mask_alpha {
                            continue;
                        }
                    }
                    samples.push(luma[row + x]);
                }
            }
            if !samples.is_empty() {
                samples.sort_unstable_by(|a, b| a.total_cmp(b));
                // 35th percentile estimates sky background cleanly even in star-dense Milky Way regions
                let idx = (samples.len() as f32 * 0.35) as usize;
                *bg_out = samples[idx.min(samples.len() - 1)];
            }
        });

    let sample_grid = |grid: &[f32], x: usize, y: usize| -> f32 {
        let fx = (x as f32 + 0.5) / (cell as f32) - 0.5;
        let fy = (y as f32 + 0.5) / (cell as f32) - 0.5;
        let x0 = (fx.floor().max(0.0) as usize).min(gx - 1);
        let y0 = (fy.floor().max(0.0) as usize).min(gy - 1);
        let x1 = (x0 + 1).min(gx - 1);
        let y1 = (y0 + 1).min(gy - 1);
        let wx = (fx - x0 as f32).clamp(0.0, 1.0);
        let wy = (fy - y0 as f32).clamp(0.0, 1.0);
        let v00 = grid[y0 * gx + x0];
        let v10 = grid[y0 * gx + x1];
        let v01 = grid[y1 * gx + x0];
        let v11 = grid[y1 * gx + x1];
        let top = v00 + (v10 - v00) * wx;
        let bot = v01 + (v11 - v01) * wx;
        top + (bot - top) * wy
    };

    // 3. Subtract local background in-place to avoid a duplicate full-frame f32 allocation
    luma.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, pixel) in row.iter_mut().enumerate().take(w) {
            *pixel -= sample_grid(&bg_grid, x, y);
        }
    });
    let sub = luma;

    // 4. Robust noise sigma estimate (MAD) over sky pixels
    let step = ((w * h) / 40000).max(1);
    let mut noise_samples = Vec::with_capacity(40000);
    for idx in (0..(w * h)).step_by(step) {
        if let Some(m) = mask {
            if m.alpha[idx] < cfg.min_mask_alpha {
                continue;
            }
        }
        noise_samples.push(sub[idx]);
    }
    if noise_samples.len() < 32 {
        return Vec::new();
    }
    let med = fast_median(&mut noise_samples);
    let mut abs_dev: Vec<f32> = noise_samples.iter().map(|&v| (v - med).abs()).collect();
    let mad = fast_median(&mut abs_dev);
    let sigma = (1.4826 * mad).max(1e-5);
    let threshold = (cfg.threshold_sigma * sigma).max(3e-4);

    // Noise of each background cell, never above that of the whole picture.
    let noise_grid: Option<Vec<f32>> = local_noise.then(|| {
        (0..gx * gy)
            .into_par_iter()
            .map(|ci| {
                let (x0, y0) = ((ci % gx) * cell, (ci / gx) * cell);
                let mut samples = Vec::with_capacity(cell * cell / 2);
                for y in y0..(y0 + cell).min(h) {
                    // Every second pixel, like a chessboard.
                    for x in (x0 + y % 2..(x0 + cell).min(w)).step_by(2) {
                        if mask.is_none_or(|m| m.alpha[y * w + x] >= cfg.min_mask_alpha) {
                            samples.push(sub[y * w + x]);
                        }
                    }
                }
                if samples.len() < 64 {
                    return sigma;
                }
                let med = fast_median(&mut samples);
                samples.iter_mut().for_each(|v| *v = (*v - med).abs());
                (1.4826 * fast_median(&mut samples)).clamp(1e-5, sigma)
            })
            .collect()
    });

    // 5. Parallel row-wise local maxima detection + hot-pixel/blob rejection + sub-pixel centroid
    let margin = 5usize;
    let candidates: Vec<Star> = (margin..(h - margin))
        .into_par_iter()
        .flat_map_iter(|y| {
            let mut row_stars = Vec::new();
            for x in margin..(w - margin) {
                let idx = y * w + x;
                if let Some(m) = mask {
                    if m.alpha[idx] < cfg.min_mask_alpha {
                        continue;
                    }
                }
                let peak = sub[idx];
                let (sigma, threshold) = match &noise_grid {
                    // Most pixels are below every possible threshold.
                    Some(_) if peak < 3e-4 => continue,
                    Some(grid) => {
                        let s = sample_grid(grid, x, y);
                        (s, (cfg.threshold_sigma * s).max(3e-4))
                    }
                    None => (sigma, threshold),
                };
                if peak < threshold {
                    continue;
                }

                // Strict local max in 5x5 window
                let mut is_max = true;
                'check: for dy in -2isize..=2 {
                    let ny = (y as isize + dy) as usize;
                    let nrow = ny * w;
                    for dx in -2isize..=2 {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let nx = (x as isize + dx) as usize;
                        let v = sub[nrow + nx];
                        if v > peak || (v == peak && (ny < y || (ny == y && nx < x))) {
                            is_max = false;
                            break 'check;
                        }
                    }
                }
                if !is_max {
                    continue;
                }

                // Reject single-pixel hot pixels (real stars have energy in 4-connected neighbors)
                let nb4_avg = 0.25
                    * (sub[idx - 1].max(0.0)
                        + sub[idx + 1].max(0.0)
                        + sub[idx - w].max(0.0)
                        + sub[idx + w].max(0.0));
                if nb4_avg < 0.08 * peak {
                    continue;
                }

                // Reject huge extended blobs (moon/clouds/large foreground lamps):
                // average at radius 4 should fall off well below peak
                let ring4_avg = 0.25
                    * (sub[y * w + (x - 4)].max(0.0)
                        + sub[y * w + (x + 4)].max(0.0)
                        + sub[(y - 4) * w + x].max(0.0)
                        + sub[(y + 4) * w + x].max(0.0));
                if ring4_avg > 0.55 * peak {
                    continue;
                }

                // Sub-pixel intensity-weighted centroid in 5x5 window
                let mut sum_w = 0.0f32;
                let mut sum_x = 0.0f32;
                let mut sum_y = 0.0f32;
                for dy in -2isize..=2 {
                    let ny = (y as isize + dy) as usize;
                    let nrow = ny * w;
                    for dx in -2isize..=2 {
                        let nx = (x as isize + dx) as usize;
                        let v = sub[nrow + nx];
                        if v > 0.0 {
                            sum_w += v;
                            sum_x += v * (nx as f32);
                            sum_y += v * (ny as f32);
                        }
                    }
                }
                if sum_w <= 0.0 {
                    continue;
                }
                row_stars.push(Star {
                    x: sum_x / sum_w,
                    y: sum_y / sum_w,
                    flux: sum_w,
                    peak,
                    snr: peak / sigma,
                });
            }
            row_stars
        })
        .collect();

    if candidates.len() <= cfg.max_stars {
        let mut out = candidates;
        out.sort_unstable_by(|a, b| b.flux.total_cmp(&a.flux));
        return out;
    }

    // 6. Grid-bucketed selection so stars are evenly distributed across center AND corners
    let bx = 8usize;
    let by = 6usize;
    let n_buckets = bx * by;
    let mut buckets: Vec<Vec<Star>> = vec![Vec::new(); n_buckets];
    for s in candidates {
        let ix = (((s.x / w as f32) * bx as f32) as usize).min(bx - 1);
        let iy = (((s.y / h as f32) * by as f32) as usize).min(by - 1);
        buckets[iy * bx + ix].push(s);
    }
    for b in &mut buckets {
        b.sort_unstable_by(|a, b| b.flux.total_cmp(&a.flux));
    }

    let per_bucket = (cfg.max_stars / n_buckets).max(2);
    let mut selected = Vec::with_capacity(cfg.max_stars);
    let mut leftovers = Vec::new();
    for b in buckets {
        for (i, s) in b.into_iter().enumerate() {
            if i < per_bucket {
                selected.push(s);
            } else {
                leftovers.push(s);
            }
        }
    }
    if selected.len() < cfg.max_stars {
        leftovers.sort_unstable_by(|a, b| b.flux.total_cmp(&a.flux));
        let need = cfg.max_stars - selected.len();
        selected.extend(leftovers.into_iter().take(need));
    }
    selected.sort_unstable_by(|a, b| b.flux.total_cmp(&a.flux));
    selected.truncate(cfg.max_stars);
    selected
}
