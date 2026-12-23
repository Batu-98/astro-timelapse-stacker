//! Classical star shape correction.
//!
//! Tracking drift, wind and lens aberrations (coma, astigmatism towards the corners) draw
//! stars out into short ovals. For every detected star this module measures how elongated
//! it is from the second moments of its light, and, only when the elongation exceeds the
//! chosen threshold, squeezes the star along its long axis until it is round. The shape of a
//! faint star drowns in noise, so it is taken from the brighter stars around it.
//!
//! The correction is a resampling of the star's own pixels inside the star's own radius:
//!
//! * nothing outside that radius is touched, and the squeeze fades to nothing at the rim,
//!   so there is no seam;
//! * no light is invented: a round star, a star too small to measure and a blob that is
//!   really two stars are all left exactly as they are;
//! * the long axis shrinks to the short one, never the other way round, so a star cannot
//!   grow.

use crate::astro::{
    detect_shape_stars, luma, max_star_radius, measure_stars, sample_bilinear, smoothstep, snr_weight, AstroStar, StarShape,
};
use crate::calibration::fast_median;
use crate::image_buf::{LinearImage, SkyMask};
use rayon::prelude::*;

/// Stars narrower than this (half width at half maximum, pixels) cannot be measured
/// reliably: their shape is mostly the pixel grid.
const MIN_HWHM: f32 = 1.0;
/// Largest squeeze of one pass. Up to here the resampling map is monotonic, which rules out
/// folds and dark rings; stronger elongation is finished by a second pass.
const MAX_SQUEEZE: f32 = 0.5;
/// Light below this share of the star's peak is ignored when measuring its shape.
const MOMENT_FLOOR: f32 = 0.12;
/// Signal to noise from which a star's own shape starts to count, and from which it alone
/// counts. Fainter stars take the shape of the brighter stars around them.
const OWN_SHAPE_SNR: (f32, f32) = (30.0, 90.0);
/// Fewest bright stars that describe the shape of a region.
const MIN_REGION_STARS: usize = 6;
/// A region is never wider than this many cells to each side (a cell is 1/16 of the short edge).
const MAX_REGION_REACH: usize = 3;

/// Shape of one star from the second moments of its light.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StarMoments {
    /// Light-weighted centre.
    pub cx: f32,
    pub cy: f32,
    /// Long axis over short axis, `>= 1`.
    pub axis_ratio: f32,
    /// Direction of the long axis, radians.
    pub angle: f32,
}

impl StarMoments {
    /// `0` for a round star, towards `1` for a line.
    pub fn ellipticity(&self) -> f32 {
        1.0 - 1.0 / self.axis_ratio
    }
}

/// Elongation as a vector: length `ln(axis ratio)`, direction twice the angle. Unlike angles,
/// these can be averaged and interpolated.
type Stretch = [f32; 2];

fn stretch_of(m: &StarMoments) -> Stretch {
    let len = m.axis_ratio.ln();
    [len * (2.0 * m.angle).cos(), len * (2.0 * m.angle).sin()]
}

/// How bright stars are drawn out in each region of the picture. Smear by the lens or by
/// tracking is nearly the same for neighbours, so faint stars, whose own shape drowns in
/// noise, are corrected with it. That also keeps them from flickering in a sequence.
struct ShapeField {
    cell: f32,
    cols: usize,
    rows: usize,
    cells: Vec<Option<Stretch>>,
}

impl ShapeField {
    fn new(img: &LinearImage, stars: &[(&AstroStar, StarShape)], rmax: f32) -> Self {
        let cell = (img.width.min(img.height) as f32 / 16.0).max(1.0);
        let cols = (img.width as f32 / cell).ceil() as usize;
        let rows = (img.height as f32 / cell).ceil() as usize;
        let measured: Vec<(usize, usize, Stretch)> = stars
            .par_iter()
            .filter(|(s, _)| s.star.snr >= OWN_SHAPE_SNR.0)
            .filter_map(|(_, shape)| {
                let (m, radius) = measure_twice(img, shape, rmax)?;
                let at = |v: f32, n: usize| ((v / cell) as usize).min(n - 1);
                (!has_companion(img, shape, radius)).then(|| (at(shape.cx, cols), at(shape.cy, rows), stretch_of(&m)))
            })
            .collect();
        // Median over a cell and its neighbours; further out where bright stars are sparse.
        let cells = (0..cols * rows)
            .into_par_iter()
            .map(|i| {
                let (cx, cy) = (i % cols, i / cols);
                (1..=MAX_REGION_REACH).find_map(|reach| {
                    let near = measured.iter().filter(|(x, y, _)| x.abs_diff(cx) <= reach && y.abs_diff(cy) <= reach);
                    let (mut a, mut b): (Vec<f32>, Vec<f32>) = near.map(|(_, _, s)| (s[0], s[1])).unzip();
                    (a.len() >= MIN_REGION_STARS).then(|| [fast_median(&mut a), fast_median(&mut b)])
                })
            })
            .collect();
        Self { cell, cols, rows, cells }
    }

    /// Interpolated between cell centres; `None` where there are too few bright stars.
    fn at(&self, x: f32, y: f32) -> Option<Stretch> {
        let (fx, fy) = ((x / self.cell - 0.5).max(0.0), (y / self.cell - 0.5).max(0.0));
        let (x0, y0) = (fx as usize, fy as usize);
        let (mut sum, mut weight) = ([0.0f32; 2], 0.0f32);
        for (cx, wx) in [(x0, 1.0 - fx.fract()), (x0 + 1, fx.fract())] {
            for (cy, wy) in [(y0, 1.0 - fy.fract()), (y0 + 1, fy.fract())] {
                let (cx, cy) = (cx.min(self.cols - 1), cy.min(self.rows - 1));
                if let Some(s) = self.cells[cy * self.cols + cx] {
                    let w = wx * wy;
                    sum = [sum[0] + w * s[0], sum[1] + w * s[1]];
                    weight += w;
                }
            }
        }
        (weight > 0.2).then(|| [sum[0] / weight, sum[1] / weight])
    }
}

/// Measure generously first, then again inside the radius that fits the long axis.
fn measure_twice(img: &LinearImage, shape: &StarShape, rmax: f32) -> Option<(StarMoments, f32)> {
    let first = star_moments(img, shape, patch_radius(shape, 2.0, rmax))?;
    let radius = patch_radius(shape, first.axis_ratio, rmax);
    Some((star_moments(img, shape, radius)?, radius))
}

/// Radius around a star that holds all of its light, long axis included.
fn patch_radius(shape: &StarShape, axis_ratio: f32, rmax: f32) -> f32 {
    (3.0 * shape.hwhm * axis_ratio.sqrt() + 2.0).clamp(4.0, rmax)
}

/// Second moments of the star's light within `radius`, or `None` when there is not enough
/// light above the background to measure.
pub(crate) fn star_moments(img: &LinearImage, shape: &StarShape, radius: f32) -> Option<StarMoments> {
    let (w, h) = (img.width as i32, img.height as i32);
    let (ix, iy) = (shape.cx.round() as i32, shape.cy.round() as i32);
    let r = radius.ceil() as i32;
    let bg = luma(shape.bg);
    let mut peak = 0.0f32;
    for dy in -1..=1 {
        for dx in -1..=1 {
            let (x, y) = ((ix + dx).clamp(0, w - 1), (iy + dy).clamp(0, h - 1));
            peak = peak.max(luma(img.get_rgb_f32(x as u32, y as u32)) - bg);
        }
    }
    if peak <= 1e-4 {
        return None;
    }
    let floor = MOMENT_FLOOR * peak;
    let light = |x: i32, y: i32| -> f32 {
        if x < 0 || y < 0 || x >= w || y >= h {
            return 0.0;
        }
        let d = (x as f32 - shape.cx).hypot(y as f32 - shape.cy);
        if d > radius {
            return 0.0;
        }
        (luma(img.get_rgb_f32(x as u32, y as u32)) - bg - floor).max(0.0)
    };

    let (mut sw, mut sx, mut sy) = (0.0f32, 0.0f32, 0.0f32);
    for dy in -r..=r {
        for dx in -r..=r {
            let v = light(ix + dx, iy + dy);
            sw += v;
            sx += v * (ix + dx) as f32;
            sy += v * (iy + dy) as f32;
        }
    }
    if sw <= 1e-6 {
        return None;
    }
    let (cx, cy) = (sx / sw, sy / sw);
    let (mut mxx, mut myy, mut mxy) = (0.0f32, 0.0f32, 0.0f32);
    for dy in -r..=r {
        for dx in -r..=r {
            let v = light(ix + dx, iy + dy);
            if v > 0.0 {
                let (ex, ey) = ((ix + dx) as f32 - cx, (iy + dy) as f32 - cy);
                mxx += v * ex * ex;
                myy += v * ey * ey;
                mxy += v * ex * ey;
            }
        }
    }
    // A pixel is a unit square, not a point: its own variance of 1/12 keeps tiny stars sane.
    let (mxx, myy, mxy) = (mxx / sw + 1.0 / 12.0, myy / sw + 1.0 / 12.0, mxy / sw);
    let half_trace = 0.5 * (mxx + myy);
    let root = (0.25 * (mxx - myy).powi(2) + mxy * mxy).sqrt();
    let (major, minor) = (half_trace + root, half_trace - root);
    if minor <= 1e-4 || !major.is_finite() {
        return None;
    }
    Some(StarMoments {
        cx,
        cy,
        axis_ratio: (major / minor).sqrt().max(1.0),
        angle: 0.5 * (2.0 * mxy).atan2(mxx - myy),
    })
}

/// True when the patch holds a second peak separated from the star's centre by a clear dip:
/// two stars close together, which must not be pulled into one.
fn has_companion(img: &LinearImage, shape: &StarShape, radius: f32) -> bool {
    let (w, h) = (img.width as i32, img.height as i32);
    let (ix, iy) = (shape.cx.round() as i32, shape.cy.round() as i32);
    let r = radius.ceil() as i32;
    let bg = luma(shape.bg);
    let at = |x: i32, y: i32| luma(img.get_rgb_f32(x.clamp(0, w - 1) as u32, y.clamp(0, h - 1) as u32)) - bg;
    let centre = at(ix, iy);
    if centre <= 1e-4 {
        return false;
    }
    for dy in -r..=r {
        for dx in -r..=r {
            let d = (dx as f32).hypot(dy as f32);
            if d < 2.5 || d > radius {
                continue;
            }
            let (x, y) = (ix + dx, iy + dy);
            if x < 1 || y < 1 || x >= w - 1 || y >= h - 1 {
                continue;
            }
            let v = at(x, y);
            if v < 0.35 * centre {
                continue;
            }
            let is_peak = (-1..=1).all(|ny| (-1..=1).all(|nx| (nx == 0 && ny == 0) || at(x + nx, y + ny) <= v));
            if !is_peak {
                continue;
            }
            // Walk from the centre to the candidate: a real second star has a valley between.
            let steps = (d * 2.0).ceil() as i32;
            let mut lowest = f32::MAX;
            for s in 1..steps {
                let t = s as f32 / steps as f32;
                let p = sample_bilinear(img, shape.cx + dx as f32 * t, shape.cy + dy as f32 * t);
                lowest = lowest.min(luma(p) - bg);
            }
            if lowest < 0.75 * v.min(centre) {
                return true;
            }
        }
    }
    false
}

/// A correction worked out for one star: the resampled patch and where it goes.
struct Plan {
    ix: i32,
    iy: i32,
    r: i32,
    radius: f32,
    cx: f32,
    cy: f32,
    patch: Vec<[f32; 3]>,
}

/// What looking at one star found, and how far from the star's listed position the
/// measurement read pixels (a conservative square half-width).
struct Analysis {
    plan: Option<Plan>,
    read_reach: i32,
}

/// Stars per batch in a pass. A batch is analysed in parallel, then applied in order.
const BATCH: usize = 256;

/// Measure one star on `img` and work out its correction, without changing `img`.
fn analyse_star(
    img: &LinearImage,
    star: &AstroStar,
    shape: &StarShape,
    rmax: f32,
    field: &ShapeField,
    strength: f32,
    threshold: f32,
) -> Analysis {
    let (w, h) = (img.width as i32, img.height as i32);
    let first_radius = patch_radius(shape, 2.0, rmax);
    // Everything below reads within 2.5 radii of the star (patch centre within one radius,
    // resampling up to 1.5 radii further out) plus a few pixels for neighbours.
    let reach = |radius: f32| (2.5 * radius.max(first_radius)).ceil() as i32 + 3;
    let skip = |radius: f32| Analysis { plan: None, read_reach: reach(radius) };
    let Some((mut m, mut radius)) = measure_twice(img, shape, rmax) else {
        return skip(rmax);
    };
    let own = smoothstep(OWN_SHAPE_SNR.0, OWN_SHAPE_SNR.1, star.star.snr);
    if let Some(region) = field.at(shape.cx, shape.cy).filter(|_| own < 1.0) {
        let mine = stretch_of(&m);
        let s = [0, 1].map(|i| region[i] + (mine[i] - region[i]) * own);
        m.axis_ratio = s[0].hypot(s[1]).exp();
        m.angle = 0.5 * s[1].atan2(s[0]);
        radius = patch_radius(shape, m.axis_ratio, rmax);
    }
    if m.ellipticity() < threshold || has_companion(img, shape, radius) {
        return skip(radius);
    }
    // Reading further out along the long axis by this factor makes the star round.
    let squeeze = ((m.axis_ratio - 1.0) * strength * snr_weight(star.star.snr)).min(MAX_SQUEEZE);
    if squeeze < 0.01 {
        return skip(radius);
    }
    let (cos, sin) = (m.angle.cos(), m.angle.sin());
    let r = radius.ceil() as i32;
    let (ix, iy) = (m.cx.round() as i32, m.cy.round() as i32);
    let side = (2 * r + 1) as usize;
    let inside = |x: i32, y: i32| x >= 0 && y >= 0 && x < w && y < h;
    let mut patch = vec![[0.0; 3]; side * side];
    for dy in -r..=r {
        for dx in -r..=r {
            if !inside(ix + dx, iy + dy) {
                continue;
            }
            let (ex, ey) = ((ix + dx) as f32 - m.cx, (iy + dy) as f32 - m.cy);
            let d = ex.hypot(ey);
            let dst = (dy + r) as usize * side + (dx + r) as usize;
            patch[dst] = if d >= radius {
                img.get_rgb_f32((ix + dx) as u32, (iy + dy) as u32)
            } else {
                // Along the long axis only, fading to nothing at the rim of the patch.
                let (u, v) = (ex * cos + ey * sin, -ex * sin + ey * cos);
                let u = u * (1.0 + squeeze * (1.0 - (d / radius).powi(2)));
                sample_bilinear(img, m.cx + u * cos - v * sin, m.cy + u * sin + v * cos)
            };
        }
    }
    Analysis {
        plan: Some(Plan { ix, iy, r, radius, cx: m.cx, cy: m.cy, patch }),
        read_reach: reach(radius),
    }
}

/// Write a planned correction into `img`.
fn apply_plan(img: &mut LinearImage, plan: &Plan) {
    let (w, h) = (img.width as i32, img.height as i32);
    let (ix, iy, r) = (plan.ix, plan.iy, plan.r);
    let side = (2 * r + 1) as usize;
    for dy in -r..=r {
        for dx in -r..=r {
            let d = ((ix + dx) as f32 - plan.cx).hypot((iy + dy) as f32 - plan.cy);
            let (x, y) = (ix + dx, iy + dy);
            if d < plan.radius && x >= 0 && y >= 0 && x < w && y < h {
                let src = plan.patch[(dy + r) as usize * side + (dx + r) as usize];
                img.set_rgb_f32(x as u32, y as u32, src);
            }
        }
    }
}

/// One pass over all stars. Returns how many were corrected.
///
/// The result is exactly that of correcting one star after another. Stars are taken in
/// batches: every star of a batch is measured in parallel on the image as it stands, then
/// the corrections are written in order. A star whose measurement could have been affected
/// by an earlier correction of the same batch (their areas touch) is measured again on the
/// updated image, as the one-by-one order would have done.
fn correct_pass(
    img: &mut LinearImage,
    stars: &[AstroStar],
    shapes: &[Option<StarShape>],
    rmax: f32,
    strength: f32,
    threshold: f32,
) -> usize {
    // Faint stars first so that where two patches overlap the brighter star has the last word.
    let mut order: Vec<(&AstroStar, StarShape)> = stars
        .iter()
        .zip(shapes)
        .filter(|(s, _)| snr_weight(s.star.snr) > 0.0)
        .filter_map(|(s, shape)| shape.map(|shape| (s, shape)))
        .filter(|(_, shape)| shape.hwhm >= MIN_HWHM)
        .collect();
    order.sort_unstable_by(|a, b| a.0.star.flux.total_cmp(&b.0.star.flux));
    let field = ShapeField::new(img, &order, rmax);

    let mut corrected = 0usize;
    for batch in order.chunks(BATCH) {
        let analyses: Vec<Analysis> = batch
            .par_iter()
            .map(|(star, shape)| analyse_star(img, star, shape, rmax, &field, strength, threshold))
            .collect();
        // Squares (centre x, centre y, half-width) already written in this batch.
        let mut written: Vec<(i32, i32, i32)> = Vec::new();
        for ((star, shape), analysis) in batch.iter().zip(analyses) {
            let (sx, sy) = (shape.cx.round() as i32, shape.cy.round() as i32);
            let touched = written.iter().any(|&(wx, wy, wr)| {
                let reach = wr + analysis.read_reach;
                (wx - sx).abs() <= reach && (wy - sy).abs() <= reach
            });
            let plan = if touched {
                analyse_star(img, star, shape, rmax, &field, strength, threshold).plan
            } else {
                analysis.plan
            };
            if let Some(plan) = plan {
                apply_plan(img, &plan);
                written.push((plan.ix, plan.iy, plan.r + 1));
                corrected += 1;
            }
        }
    }
    corrected
}

/// Make elongated stars round. `strength` is `0..=1`, `threshold` the ellipticity
/// (`1 - short axis / long axis`) from which a star counts as elongated. Returns the number
/// of stars that were corrected.
pub(crate) fn correct_star_shapes(
    img: &mut LinearImage,
    stars: &[AstroStar],
    shapes: &[Option<StarShape>],
    rmax: f32,
    strength: f32,
    threshold: f32,
) -> usize {
    let strength = strength.clamp(0.0, 1.0);
    let threshold = threshold.clamp(0.02, 0.9);
    let first = correct_pass(img, stars, shapes, rmax, strength, threshold);
    if first == 0 {
        return 0;
    }
    // Stars longer than one pass can handle get the remainder now; the rest are below the
    // threshold by this time and are skipped.
    let again = measure_stars(img, stars, rmax);
    correct_pass(img, stars, &again, rmax, strength, threshold);
    first
}

/// Mean ellipticity of the stars in `img` and how many were measured. `None` without stars.
///
/// A diagnostic: it uses the same detection as the correction and every star's own shape.
pub fn mean_star_ellipticity(img: &LinearImage, mask: Option<&SkyMask>) -> Option<(f32, usize)> {
    if img.width < 32 || img.height < 32 {
        return None;
    }
    let stars = detect_shape_stars(img, mask);
    let rmax = max_star_radius(img.width, img.height);
    let shapes = measure_stars(img, &stars, rmax);
    let values: Vec<f32> = stars
        .iter()
        .zip(&shapes)
        .filter(|(s, _)| snr_weight(s.star.snr) > 0.0)
        .filter_map(|(_, shape)| shape.as_ref())
        .filter(|shape| shape.hwhm >= MIN_HWHM)
        .filter_map(|shape| {
            measure_twice(img, shape, rmax)
        })
        .map(|(m, _)| m.ellipticity())
        .collect();
    (!values.is_empty()).then(|| (values.iter().sum::<f32>() / values.len() as f32, values.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::astro::{apply_astro, AstroConfig, AstroState};

    /// One star: position, sigma along / across its long axis, angle, brightness.
    #[derive(Clone, Copy)]
    struct Blob {
        x: f32,
        y: f32,
        long: f32,
        short: f32,
        angle: f32,
        amp: f32,
    }

    fn render(w: u32, h: u32, blobs: &[Blob], noise: f32) -> LinearImage {
        let bg = [0.05f32, 0.055, 0.065];
        let mut buf = vec![bg; (w * h) as usize];
        for b in blobs {
            let (cos, sin) = (b.angle.cos(), b.angle.sin());
            let r = (5.0 * b.long).ceil() as i32;
            for dy in -r..=r {
                for dx in -r..=r {
                    let (x, y) = (b.x.round() as i32 + dx, b.y.round() as i32 + dy);
                    if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
                        continue;
                    }
                    let (ex, ey) = (x as f32 - b.x, y as f32 - b.y);
                    let (u, v) = (ex * cos + ey * sin, -ex * sin + ey * cos);
                    let g = b.amp * (-(u * u) / (2.0 * b.long * b.long) - (v * v) / (2.0 * b.short * b.short)).exp();
                    let p = &mut buf[(y as u32 * w + x as u32) as usize];
                    p[0] += g * 0.95;
                    p[1] += g;
                    p[2] += g * 0.9;
                }
            }
        }
        let mut seed = 12345u32;
        let mut rnd = || {
            let mut s = 0.0f32;
            for _ in 0..6 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                s += (seed >> 8) as f32 / (1u32 << 24) as f32;
            }
            s - 3.0
        };
        let mut img = LinearImage::new_zeroed(w, h);
        for (i, p) in buf.iter().enumerate() {
            let (x, y) = (i as u32 % w, i as u32 / w);
            img.set_rgb_f32(x, y, [p[0] + noise * rnd(), p[1] + noise * rnd(), p[2] + noise * rnd()]);
        }
        img
    }

    /// Grid of stars; `shape(i)` gives each one's sigmas and angle.
    fn field(shape: impl Fn(usize) -> (f32, f32, f32)) -> (LinearImage, Vec<Blob>) {
        let (w, h) = (640u32, 480u32);
        let mut blobs = Vec::new();
        for gy in 0..6 {
            for gx in 0..8 {
                let i = blobs.len();
                let (long, short, angle) = shape(i);
                blobs.push(Blob {
                    x: 45.0 + gx as f32 * 78.0 + 0.3,
                    y: 45.0 + gy as f32 * 78.0 - 0.4,
                    long,
                    short,
                    angle,
                    amp: 0.22 + 0.04 * (i % 5) as f32,
                });
            }
        }
        (render(w, h, &blobs, 0.0015), blobs)
    }

    fn shape_cfg(strength: f32, threshold: f32) -> AstroConfig {
        AstroConfig {
            star_shape_enabled: true,
            star_shape_strength: strength,
            star_shape_threshold: threshold,
            ..Default::default()
        }
    }

    /// Bright local peaks: a simple, independent count of "points of light".
    fn peaks(img: &LinearImage) -> Vec<(u32, u32)> {
        let l = |x: u32, y: u32| luma(img.get_rgb_f32(x, y));
        let mut out = Vec::new();
        for y in 2..img.height - 2 {
            for x in 2..img.width - 2 {
                let v = l(x, y);
                if v < 0.10 {
                    continue;
                }
                let mut top = true;
                for dy in -2i32..=2 {
                    for dx in -2i32..=2 {
                        if (dx, dy) != (0, 0) {
                            let n = l((x as i32 + dx) as u32, (y as i32 + dy) as u32);
                            if n > v || (n == v && (dy, dx) < (0, 0)) {
                                top = false;
                            }
                        }
                    }
                }
                if top {
                    out.push((x, y));
                }
            }
        }
        out
    }

    /// Roadmap criterion: on elongated stars the mean ellipticity drops clearly and no new
    /// point of light appears.
    #[test]
    fn elongated_stars_become_round_without_new_points() {
        // Everything trailed the same way, like a tracking error: 2.6 x 1.5 px sigma.
        let (src, blobs) = field(|_| (2.6, 1.5, 0.6));
        let (before, n_before) = mean_star_ellipticity(&src, None).unwrap();
        assert_eq!(n_before, blobs.len());
        assert!(before > 0.35, "the test field must be elongated ({before})");

        let mut img = src.clone();
        apply_astro(&mut img, None, &shape_cfg(1.0, 0.15), &mut AstroState::default());
        let (after, n_after) = mean_star_ellipticity(&img, None).unwrap();
        assert_eq!(n_after, n_before, "every star is still there and nothing was added");
        assert!(after < 0.12 && after < before * 0.35, "ellipticity {before} -> {after}");

        // Same points of light, in the same places.
        let (p0, p1) = (peaks(&src), peaks(&img));
        assert_eq!(p0.len(), blobs.len());
        assert_eq!(p1.len(), p0.len(), "no star lost, none invented");
        for a in &p0 {
            let stayed = p1.iter().any(|b| a.0.abs_diff(b.0) <= 1 && a.1.abs_diff(b.1) <= 1);
            assert!(stayed, "the star at {a:?} moved");
        }
        // Stars only shrink along their long axis: never brighter than before, and less light.
        let sum = |i: &LinearImage| i.data.iter().map(|v| *v as u64).sum::<u64>();
        let max = |i: &LinearImage| *i.data.iter().max().unwrap();
        assert!(max(&img) <= max(&src) + 40);
        assert!(sum(&img) < sum(&src));

        // Half strength goes part of the way.
        let mut half = src.clone();
        apply_astro(&mut half, None, &shape_cfg(0.5, 0.15), &mut AstroState::default());
        let (mid, _) = mean_star_ellipticity(&half, None).unwrap();
        assert!(mid > after + 0.05 && mid < before - 0.05, "{before} > {mid} > {after}");
    }

    #[test]
    fn coma_like_stars_get_rounder_and_strong_trails_take_two_passes() {
        // Corner coma: elongation grows with distance from the centre and points outwards.
        let (src, _) = field(|i| {
            let (gx, gy) = ((i % 8) as f32 - 3.5, (i / 8) as f32 - 2.5);
            let far = gx.hypot(gy) / 4.3;
            (1.6 + 1.6 * far, 1.6, gy.atan2(gx))
        });
        let (before, n) = mean_star_ellipticity(&src, None).unwrap();
        let mut img = src.clone();
        apply_astro(&mut img, None, &shape_cfg(1.0, 0.15), &mut AstroState::default());
        let (after, n_after) = mean_star_ellipticity(&img, None).unwrap();
        assert_eq!(n, n_after);
        assert!(after < before * 0.5, "ellipticity {before} -> {after}");
        assert_eq!(peaks(&img).len(), peaks(&src).len());

        // 2:1 trails are beyond a single pass and still come out round.
        let (src, _) = field(|_| (3.2, 1.6, -0.9));
        let (before, _) = mean_star_ellipticity(&src, None).unwrap();
        let mut img = src.clone();
        apply_astro(&mut img, None, &shape_cfg(1.0, 0.15), &mut AstroState::default());
        let (after, _) = mean_star_ellipticity(&img, None).unwrap();
        assert!(before > 0.45 && after < 0.15, "ellipticity {before} -> {after}");
    }

    #[test]
    fn round_stars_small_stars_and_everything_outside_a_star_are_untouched() {
        // Round stars: bit-identical output.
        let (round, _) = field(|_| (1.8, 1.8, 0.0));
        let mut img = round.clone();
        apply_astro(&mut img, None, &shape_cfg(1.0, 0.15), &mut AstroState::default());
        assert!(img.data == round.data, "round stars must not be resampled");

        // Stars too small to measure (most stars of a proxy): untouched even if lopsided.
        let (tiny, _) = field(|_| (0.9, 0.45, 0.3));
        let mut img = tiny.clone();
        apply_astro(&mut img, None, &shape_cfg(1.0, 0.05), &mut AstroState::default());
        assert!(img.data == tiny.data);

        // Elongated stars below the threshold: untouched; above it: only pixels near a star.
        let (src, blobs) = field(|_| (2.4, 1.6, 1.1));
        let mut img = src.clone();
        apply_astro(&mut img, None, &shape_cfg(1.0, 0.6), &mut AstroState::default());
        assert!(img.data == src.data, "below the elongation threshold");
        apply_astro(&mut img, None, &shape_cfg(1.0, 0.15), &mut AstroState::default());
        let rmax = max_star_radius(src.width, src.height);
        let mut changed = 0usize;
        for y in 0..src.height {
            for x in 0..src.width {
                if img.get_rgb_f32(x, y) != src.get_rgb_f32(x, y) {
                    changed += 1;
                    let near = blobs.iter().any(|b| (x as f32 - b.x).hypot(y as f32 - b.y) <= rmax + 1.0);
                    assert!(near, "pixel ({x}, {y}) is outside every star and was changed");
                }
            }
        }
        assert!(changed > 500);

        // Masked-out stars are not detected, so they are not touched either.
        let mut img = src.clone();
        let ground = SkyMask::empty(src.width, src.height);
        apply_astro(&mut img, Some(&ground), &shape_cfg(1.0, 0.15), &mut AstroState::default());
        assert!(img.data == src.data);
    }

    #[test]
    fn a_close_pair_of_stars_is_not_merged_into_one() {
        // Two round stars 7 px apart: together they look like one long blob.
        let mut blobs = Vec::new();
        for gy in 0..4 {
            for gx in 0..5 {
                let (x, y) = (70.0 + gx as f32 * 120.0, 70.0 + gy as f32 * 110.0);
                for (ox, amp) in [(-3.5f32, 0.30f32), (3.5, 0.26)] {
                    blobs.push(Blob {
                        x: x + ox,
                        y,
                        long: 1.7,
                        short: 1.7,
                        angle: 0.0,
                        amp,
                    });
                }
            }
        }
        let src = render(640, 480, &blobs, 0.0015);
        let pairs_before = peaks(&src).len();
        assert_eq!(pairs_before, blobs.len(), "both stars of every pair are separate peaks");
        let mut img = src.clone();
        apply_astro(&mut img, None, &shape_cfg(1.0, 0.1), &mut AstroState::default());
        assert_eq!(peaks(&img).len(), pairs_before, "a double star must stay double");
        assert!(img.data == src.data, "pairs are left exactly as they are");
    }

    #[test]
    fn moments_report_axis_ratio_and_angle() {
        for (long, short, angle) in [(3.0f32, 1.5f32, 0.0f32), (3.0, 1.5, 0.8), (2.4, 2.0, -1.2), (2.0, 2.0, 0.0)] {
            let img = render(
                96,
                96,
                &[Blob {
                    x: 48.2,
                    y: 47.7,
                    long,
                    short,
                    angle,
                    amp: 0.4,
                }],
                0.0,
            );
            let shape = StarShape {
                cx: 48.0,
                cy: 48.0,
                bg: [0.05, 0.055, 0.065],
                hwhm: 2.0,
            };
            let m = star_moments(&img, &shape, 18.0).unwrap();
            assert!((m.cx - 48.2).abs() < 0.1 && (m.cy - 47.7).abs() < 0.1);
            // Ignoring the faint skirt narrows both axes alike, so the ratio survives.
            assert!((m.axis_ratio - long / short).abs() < 0.12, "{} vs {}", m.axis_ratio, long / short);
            if long > short * 1.1 {
                let diff = (m.angle - angle).rem_euclid(std::f32::consts::PI);
                assert!(diff.min(std::f32::consts::PI - diff) < 0.06, "angle {} vs {angle}", m.angle);
            }
        }
    }

    /// Faint, smeared stars in the calm corners of a large frame whose middle is full of
    /// Milky Way grain. One threshold for the whole frame, on a reduced copy, misses them.
    #[test]
    fn faint_corner_stars_of_a_large_frame_become_round() {
        let (w, h) = (3000u32, 2000u32);
        let mut blobs = Vec::new();
        for (x0, y0) in [(60.0, 60.0), (2440.0, 60.0), (60.0, 1640.0), (2440.0, 1640.0)] {
            for i in 0..56 {
                blobs.push(Blob {
                    x: x0 + (i % 8) as f32 * 68.0 + 0.13 * (i % 7) as f32,
                    y: y0 + (i / 8) as f32 * 46.0 + 0.17 * (i % 5) as f32,
                    long: 2.2,
                    short: 1.2,
                    angle: 0.5,
                    amp: 0.01,
                });
            }
        }
        let mut src = render(w, h, &blobs, 0.0012);
        let mut seed = 77u32;
        for y in 420..1580 {
            for x in 0..w {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let grain = ((seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 0.06;
                src.set_rgb_f32(x, y, src.get_rgb_f32(x, y).map(|v| v + grain));
            }
        }
        // One faint star is too noisy to judge, the mean of all of them is not.
        let mean_star = |img: &LinearImage| {
            let mut sum = LinearImage::new_zeroed(41, 41);
            for y in 0..41u32 {
                for x in 0..41u32 {
                    let mean = blobs.iter().map(|b| {
                        luma(sample_bilinear(img, b.x + x as f32 - 20.0, b.y + y as f32 - 20.0))
                    });
                    let v = (mean.sum::<f32>() / blobs.len() as f32 - 0.05) * 20.0;
                    sum.set_rgb_f32(x, y, [v; 3]);
                }
            }
            let bg = sum.get_rgb_f32(2, 2);
            let shape = StarShape { cx: 20.0, cy: 20.0, bg, hwhm: 2.0 };
            star_moments(&sum, &shape, 9.0).unwrap().ellipticity()
        };
        let mut img = src.clone();
        apply_astro(&mut img, None, &shape_cfg(1.0, 0.15), &mut AstroState::default());
        let (before, after) = (mean_star(&src), mean_star(&img));
        assert!(before > 0.35, "{before}");
        assert!(after < 0.5 * before, "ellipticity {before} -> {after}");
    }

    /// Noise makes a faint round star look lopsided. Its bright neighbours show that it is not.
    #[test]
    fn faint_round_stars_among_bright_round_stars_are_untouched() {
        let mut blobs = Vec::new();
        for i in 0..176 {
            blobs.push(Blob {
                x: 30.0 + (i % 16) as f32 * 38.0 + 0.13 * (i % 7) as f32,
                y: 30.0 + (i / 16) as f32 * 41.0 + 0.17 * (i % 5) as f32,
                long: 1.7,
                short: 1.7,
                angle: 0.0,
                amp: if (i + i / 16) % 2 == 0 { 0.3 } else { 0.012 },
            });
        }
        let src = render(640, 480, &blobs, 0.004);
        let faint = detect_shape_stars(&src, None).iter().filter(|s| s.star.snr < OWN_SHAPE_SNR.0).count();
        assert!(faint > 60, "the faint stars must be found ({faint})");
        let mut img = src.clone();
        apply_astro(&mut img, None, &shape_cfg(1.0, 0.15), &mut AstroState::default());
        assert!(img.data == src.data);
    }
}
