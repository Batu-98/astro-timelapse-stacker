//! The lens of a sequence, found from its own stars.
//!
//! Between two frames of a night sky the camera only turns relative to the stars. Once the lens is
//! known, one rotation per frame describes the whole image, also corners with hardly any stars.

use crate::align::StarTransform;
use crate::platesolve::fit_rotation;
use crate::stars::Star;
use nalgebra::{DMatrix, DVector, Matrix3, Rotation3, Vector3};
use std::sync::Arc;

/// Entries of the table that turns an undistorted radius into a distorted one.
const TABLE: usize = 2048;
/// Largest distance from the principal point the lens describes, in half image diagonals.
const FIELD: f64 = 1.1;
/// Matches needed over all calibration frames.
const MIN_PAIRS: usize = 150;
/// Matches a frame needs to take part, and how many such frames are needed.
const MIN_FRAME_PAIRS: usize = 12;
const MIN_FRAMES: usize = 3;
/// `sky_motion` some frame needs: the focal length cannot be told from less.
pub(crate) const MIN_MOTION: f64 = 0.01;
/// How far the principal point usually is from the centre, in half image diagonals.
const CENTER_SPREAD: f64 = 0.02;
/// Usual size of the radial terms.
const RADIAL_SPREAD: f64 = 0.1;
/// Residuals beyond this many pixels lose weight in the fit.
const SOFT_PX: f64 = 0.5;
/// Lens parameters: log of the focal length, principal point, three radial terms.
const LENS_PARAMS: usize = 6;

/// Pinhole camera with radial distortion: `ru = rd (1 + k1 q + k2 q² + k3 q³)`, where `q` is the
/// square of the distance from the principal point in half image diagonals.
#[derive(Clone, Debug)]
pub(crate) struct Lens {
    focal: f64,
    center: (f64, f64),
    radial: [f64; 3],
    half_diag: f64,
    /// `rd / ru` for equal steps of `ru²`, up to `max_ru2`.
    table: Vec<f64>,
    max_ru2: f64,
}

impl Lens {
    /// `None` if the radial terms fold the image or a number is not finite.
    fn new(focal: f64, center: (f64, f64), radial: [f64; 3], half_diag: f64) -> Option<Self> {
        let undistort = |rd: f64| rd * radial_factor(&radial, (rd / half_diag).powi(2));
        let max_rd = half_diag * FIELD;
        let steps = 4 * TABLE;
        let mut before = 0.0;
        for i in 1..=steps {
            let ru = undistort(max_rd * i as f64 / steps as f64);
            if ru <= before || !ru.is_finite() {
                return None;
            }
            before = ru;
        }
        let max_ru2 = before * before;
        if ![focal, center.0, center.1, max_ru2].iter().all(|v| v.is_finite()) || focal < 1.0 {
            return None;
        }
        let table = (0..=TABLE)
            .map(|i| {
                let ru = (max_ru2 * i as f64 / TABLE as f64).sqrt();
                let (mut lo, mut hi) = (0.0, max_rd);
                for _ in 0..60 {
                    let mid = 0.5 * (lo + hi);
                    if undistort(mid) < ru {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                if i == 0 { 1.0 } else { lo / ru }
            })
            .collect();
        Some(Self {
            focal,
            center,
            radial,
            half_diag,
            table,
            max_ru2,
        })
    }

    /// Direction of a pixel, with `z = 1`.
    #[inline]
    fn direction(&self, x: f64, y: f64) -> Vector3<f64> {
        let (dx, dy) = (x - self.center.0, y - self.center.1);
        let q = (dx * dx + dy * dy) / (self.half_diag * self.half_diag);
        let g = radial_factor(&self.radial, q) / self.focal;
        Vector3::new(dx * g, dy * g, 1.0)
    }

    /// Pixel of a direction; `None` behind the camera or outside the field of the lens.
    #[inline]
    fn project(&self, v: &Vector3<f64>) -> Option<(f64, f64)> {
        if v.z <= 1e-6 {
            return None;
        }
        let (u, w) = (v.x / v.z * self.focal, v.y / v.z * self.focal);
        let at = (u * u + w * w) / self.max_ru2 * TABLE as f64;
        if at >= TABLE as f64 || !at.is_finite() {
            return None;
        }
        let i = at as usize;
        let g = self.table[i] + (self.table[i + 1] - self.table[i]) * (at - i as f64);
        Some((self.center.0 + u * g, self.center.1 + w * g))
    }
}

#[inline]
fn radial_factor(k: &[f64; 3], q: f64) -> f64 {
    1.0 + q * (k[0] + q * (k[1] + q * k[2]))
}

/// Maps a reference pixel to a frame: the lens, and how the camera turned in between.
#[derive(Clone, Debug)]
pub(crate) struct LensWarp {
    lens: Arc<Lens>,
    rotation: Matrix3<f64>,
}

impl LensWarp {
    /// Best rotation for matched stars `(reference, frame)`.
    pub(crate) fn fit(lens: &Arc<Lens>, pairs: &[(&Star, &Star)]) -> Option<Self> {
        let rays = |pick: fn(&(&Star, &Star)) -> (f64, f64)| -> Vec<[f64; 3]> {
            pairs
                .iter()
                .map(|p| {
                    let (x, y) = pick(p);
                    lens.direction(x, y).into()
                })
                .collect()
        };
        let from = rays(|p| (p.0.x as f64, p.0.y as f64));
        let to = rays(|p| (p.1.x as f64, p.1.y as f64));
        let (rotation, _) = fit_rotation(&from, &to)?;
        Some(Self {
            lens: Arc::clone(lens),
            rotation,
        })
    }

    #[inline]
    pub(crate) fn map(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        self.lens.project(&(self.rotation * self.lens.direction(x, y)))
    }
}

/// Stars of a calibration frame and its rough transform from the reference.
pub(crate) struct CalibrationFrame {
    pub(crate) stars: Vec<Star>,
    pub(crate) rough: StarTransform,
}

/// How far the corners and the centre move at most, in image diagonals.
pub(crate) fn sky_motion(rough: &StarTransform, width: u32, height: u32) -> f64 {
    let (w, h) = (width as f32, height as f32);
    [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h), (0.5 * w, 0.5 * h)]
        .map(|(x, y)| {
            let (mx, my) = rough.map_point(x, y);
            ((mx - x).hypot(my - y) / w.hypot(h)) as f64
        })
        .into_iter()
        .fold(0.0, f64::max)
}

type Pair = ((f64, f64), (f64, f64));

/// Find the lens from frames of one sequence. `None` if the stars do not settle it.
pub(crate) fn fit_lens(
    ref_stars: &[Star],
    frames: &[CalibrationFrame],
    width: u32,
    height: u32,
) -> Option<Lens> {
    let (w, h) = (width as f64, height as f64);
    let half_diag = 0.5 * w.hypot(h);
    let middle = (0.5 * (w - 1.0), 0.5 * (h - 1.0));
    let (mut used, mut pairs): (Vec<&CalibrationFrame>, Vec<Vec<Pair>>) = frames
        .iter()
        .map(|f| {
            let matched = match_stars(ref_stars, &f.stars, 2.0, |x, y| {
                let (mx, my) = f.rough.map_point(x as f32, y as f32);
                Some((mx as f64, my as f64))
            });
            (f, matched)
        })
        .filter(|(_, p)| p.len() >= MIN_FRAME_PAIRS)
        .unzip();
    let motion = used.iter().map(|f| sky_motion(&f.rough, width, height)).fold(0.0, f64::max);
    if used.len() < MIN_FRAMES || motion < MIN_MOTION {
        return None;
    }

    // Start: the undistorted focal length that explains the matches best.
    let start = (0..40)
        .filter_map(|i| {
            let focal = w.max(h) * 0.35 * (12.0f64 / 0.35).powf(i as f64 / 39.0);
            let lens = Lens::new(focal, middle, [0.0; 3], half_diag)?;
            let turns = rotations(&lens, &pairs)?;
            let mut errors: Vec<f64> = residuals(&lens, &turns, &pairs).map(|r| r.norm()).collect();
            let mid = errors.len() / 2;
            let error = *errors.select_nth_unstable_by(mid, f64::total_cmp).1;
            Some((error, lens, turns))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))?;
    let (_, mut lens, mut turns) = start;

    (lens, turns) = refine(lens, turns, &pairs, middle, true)?;
    for radius in [8.0, 5.0, 3.0, 3.0] {
        let mut kept = (Vec::new(), Vec::new(), Vec::new());
        for (f, turn) in used.into_iter().zip(turns) {
            let matched = match_stars(ref_stars, &f.stars, radius, |x, y| {
                lens.project(&(turn * lens.direction(x, y)))
            });
            if matched.len() >= MIN_FRAME_PAIRS {
                kept.0.push(f);
                kept.1.push(turn);
                kept.2.push(matched);
            }
        }
        (used, turns, pairs) = kept;
        if used.len() < MIN_FRAMES {
            return None;
        }
        (lens, turns) = refine(lens, turns, &pairs, middle, false)?;
    }
    let total: usize = pairs.iter().map(Vec::len).sum();
    log::info!(
        "Lens from {total} star matches in {} frames: focal {:.0} px, centre ({:.0}, {:.0}), radial {:.3?}",
        used.len(),
        lens.focal,
        lens.center.0,
        lens.center.1,
        lens.radial
    );
    (total >= MIN_PAIRS).then_some(lens)
}

/// Pair each reference star with the nearest free frame star around its mapped position.
fn match_stars(
    ref_stars: &[Star],
    stars: &[Star],
    radius: f64,
    map: impl Fn(f64, f64) -> Option<(f64, f64)>,
) -> Vec<Pair> {
    crate::align::pair_stars(ref_stars, stars, radius * radius, map)
        .into_iter()
        .map(|(r, s)| {
            let (r, s) = (&ref_stars[r], &stars[s]);
            ((r.x as f64, r.y as f64), (s.x as f64, s.y as f64))
        })
        .collect()
}

fn rotations(lens: &Lens, pairs: &[Vec<Pair>]) -> Option<Vec<Matrix3<f64>>> {
    pairs
        .iter()
        .map(|list| {
            let rays = |pick: fn(&Pair) -> (f64, f64)| -> Vec<[f64; 3]> {
                list.iter()
                    .map(|p| lens.direction(pick(p).0, pick(p).1).into())
                    .collect()
            };
            Some(fit_rotation(&rays(|p| p.0), &rays(|p| p.1))?.0)
        })
        .collect()
}

/// Difference of the two directions of each match, about in pixels.
fn residuals<'a>(
    lens: &'a Lens,
    turns: &'a [Matrix3<f64>],
    pairs: &'a [Vec<Pair>],
) -> impl Iterator<Item = Vector3<f64>> + 'a {
    pairs.iter().zip(turns).flat_map(move |(list, turn)| {
        list.iter().map(move |&(r, s)| {
            let from = turn * lens.direction(r.0, r.1).normalize();
            (from - lens.direction(s.0, s.1).normalize()) * lens.focal
        })
    })
}

/// Lens with changed parameters.
fn stepped(lens: &Lens, d: &[f64]) -> Option<Lens> {
    let hd = lens.half_diag;
    Lens::new(
        lens.focal * d[0].exp(),
        (lens.center.0 + d[1] * hd, lens.center.1 + d[2] * hd),
        std::array::from_fn(|i| lens.radial[i] + d[3 + i]),
        hd,
    )
}

/// Distance of the lens parameters from their usual values, in usual deviations.
fn prior(lens: &Lens, middle: (f64, f64)) -> [f64; LENS_PARAMS] {
    let c = CENTER_SPREAD * lens.half_diag;
    let k = lens.radial.map(|k| k / RADIAL_SPREAD);
    [
        0.0,
        (lens.center.0 - middle.0) / c,
        (lens.center.1 - middle.1) / c,
        k[0],
        k[1],
        k[2],
    ]
}

fn soft_cost(r2: f64) -> f64 {
    let s2 = SOFT_PX * SOFT_PX;
    2.0 * s2 * ((1.0 + r2 / s2).sqrt() - 1.0)
}

/// Least squares over the lens and one rotation per frame (Levenberg-Marquardt).
/// `simple` changes only the focal length and the first radial term.
fn refine(
    mut lens: Lens,
    mut turns: Vec<Matrix3<f64>>,
    pairs: &[Vec<Pair>],
    middle: (f64, f64),
    simple: bool,
) -> Option<(Lens, Vec<Matrix3<f64>>)> {
    let size = LENS_PARAMS + 3 * pairs.len();
    let cost = |lens: &Lens, turns: &[Matrix3<f64>]| -> f64 {
        residuals(lens, turns, pairs)
            .map(|r| soft_cost(r.norm_squared()))
            .sum::<f64>()
            + prior(lens, middle).iter().map(|p| p * p).sum::<f64>()
    };
    const STEP: f64 = 1e-5;
    let mut best = cost(&lens, &turns);
    let mut damping = 1e-4;
    for _ in 0..30 {
        let now: Vec<Vector3<f64>> = residuals(&lens, &turns, pairs).collect();
        let mut slopes: Vec<Vec<Vector3<f64>>> = Vec::with_capacity(LENS_PARAMS);
        for p in 0..LENS_PARAMS {
            let mut d = [0.0; LENS_PARAMS];
            d[p] = STEP;
            let moved = stepped(&lens, &d)?;
            slopes.push(
                residuals(&moved, &turns, pairs)
                    .zip(&now)
                    .map(|(a, b)| (a - b) / STEP)
                    .collect(),
            );
        }

        let mut normal = DMatrix::<f64>::zeros(size, size);
        let mut right = DVector::<f64>::zeros(size);
        let mut n = 0;
        for (f, (list, turn)) in pairs.iter().zip(&turns).enumerate() {
            let at = LENS_PARAMS + 3 * f;
            for &(r, _) in list {
                let res = now[n];
                let weight = 1.0 / (1.0 + res.norm_squared() / (SOFT_PX * SOFT_PX)).sqrt();
                // Turning a direction `a` by a small `d` moves it by `d x a`.
                let a = turn * lens.direction(r.0, r.1).normalize() * lens.focal;
                let turn_slopes = [
                    Vector3::new(0.0, -a.z, a.y),
                    Vector3::new(a.z, 0.0, -a.x),
                    Vector3::new(-a.y, a.x, 0.0),
                ];
                let column = |i: usize| -> (usize, Vector3<f64>) {
                    if i < LENS_PARAMS {
                        (i, slopes[i][n])
                    } else {
                        (at + i - LENS_PARAMS, turn_slopes[i - LENS_PARAMS])
                    }
                };
                for i in 0..LENS_PARAMS + 3 {
                    let (row, vi) = column(i);
                    right[row] -= weight * vi.dot(&res);
                    for j in 0..LENS_PARAMS + 3 {
                        let (col, vj) = column(j);
                        normal[(row, col)] += weight * vi.dot(&vj);
                    }
                }
                n += 1;
            }
        }
        let spreads = [f64::INFINITY, CENTER_SPREAD, CENTER_SPREAD]
            .into_iter()
            .chain([RADIAL_SPREAD; 3]);
        for (i, (p, spread)) in prior(&lens, middle).into_iter().zip(spreads).enumerate() {
            normal[(i, i)] += 1.0 / (spread * spread);
            right[i] -= p / spread;
        }
        if simple {
            for i in [1, 2, 4, 5] {
                normal.row_mut(i).fill(0.0);
                normal.column_mut(i).fill(0.0);
                normal[(i, i)] = 1.0;
                right[i] = 0.0;
            }
        }

        let mut improved = false;
        while damping < 1e8 {
            let mut damped = normal.clone();
            for i in 0..size {
                damped[(i, i)] += damping * normal[(i, i)].max(1e-9);
            }
            if let Some(step) = damped.cholesky().map(|c| c.solve(&right)) {
                if let Some(next) = stepped(&lens, &step.as_slice()[..LENS_PARAMS]) {
                    let next_turns: Vec<_> = turns
                        .iter()
                        .enumerate()
                        .map(|(f, turn)| {
                            let at = LENS_PARAMS + 3 * f;
                            let by = Vector3::new(step[at], step[at + 1], step[at + 2]);
                            Rotation3::new(by).matrix() * turn
                        })
                        .collect();
                    let next_cost = cost(&next, &next_turns);
                    if next_cost < best {
                        improved = best - next_cost > 1e-7 * best;
                        (lens, turns, best) = (next, next_turns, next_cost);
                        damping = (damping * 0.1).max(1e-9);
                        break;
                    }
                }
            }
            damping *= 10.0;
        }
        if !improved {
            break;
        }
    }
    Some((lens, turns))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::align::{AlignConfig, GuidedAligner};

    const W: u32 = 3000;
    const H: u32 = 2000;

    fn camera(focal: f64, center: (f64, f64), radial: [f64; 3]) -> Lens {
        let (w, h) = (W as f64, H as f64);
        let middle = (0.5 * (w - 1.0) + center.0, 0.5 * (h - 1.0) + center.1);
        Lens::new(focal, middle, radial, 0.5 * w.hypot(h)).expect("a usable lens")
    }

    fn lenses() -> [Lens; 4] {
        [
            // Like the 24 mm lens of the test sequence, a strong wide lens, a plain one, a long one.
            camera(2060.0, (4.0, 22.0), [0.05, -0.048, 0.013]),
            camera(1500.0, (-15.0, 10.0), [0.30, -0.08, 0.02]),
            camera(2500.0, (0.0, 0.0), [0.0; 3]),
            camera(12_000.0, (10.0, -10.0), [-0.02, 0.0, 0.0]),
        ]
    }

    fn random(seed: u64) -> impl FnMut() -> f64 {
        let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    /// The camera at frame `k`: the sky turns about a pole well above the image.
    fn turn(k: f64, step_deg: f64) -> Matrix3<f64> {
        let pole = nalgebra::Unit::new_normalize(Vector3::new(0.1, -0.8, 0.6));
        *Rotation3::from_axis_angle(&pole, (k * step_deg).to_radians()).matrix()
    }

    /// Stars a frame shows: about 350, measured to about 0.1 px, a tenth of them missed.
    fn visible(lens: &Lens, turn: &Matrix3<f64>, seed: u64) -> Vec<Star> {
        let mut unit = random(7);
        let mut noise = random(1000 + seed);
        let reach = lens.max_ru2.sqrt() / lens.focal * 2.5;
        let mut stars = Vec::new();
        for i in 0..2600 {
            let (u, v) = (unit() * 2.0 - 1.0, unit() * 2.0 - 1.0);
            let Some((x, y)) = lens.project(&(turn * Vector3::new(u * reach, v * reach, 1.0))) else {
                continue;
            };
            if noise() < 0.1 || x < 0.0 || y < 0.0 || x > (W - 1) as f64 || y > (H - 1) as f64 {
                continue;
            }
            stars.push(Star {
                x: (x + 0.4 * (noise() - 0.5)) as f32,
                y: (y + 0.4 * (noise() - 0.5)) as f32,
                flux: (i % 97) as f32 / 97.0 + noise() as f32,
                peak: 0.5,
                snr: 20.0,
            });
        }
        stars.sort_by(|a, b| b.flux.total_cmp(&a.flux));
        stars.truncate(400);
        stars
    }

    /// Reference stars and `count` frames on each side, roughly aligned as in a real run.
    fn sequence(lens: &Lens, count: i32, step_deg: f64) -> (Vec<Star>, Vec<(f64, CalibrationFrame)>) {
        let reference = visible(lens, &Matrix3::identity(), 0);
        let mut frames = Vec::new();
        for side in [-1, 1] {
            let mut aligner = GuidedAligner::new(&reference, W, H, AlignConfig::default());
            for k in 1..=count {
                let k = (side * k) as f64;
                let stars = visible(lens, &turn(k, step_deg), (k + 100.0) as u64);
                if let Ok(rough) = aligner.align(stars.clone()) {
                    frames.push((k, CalibrationFrame { stars, rough }));
                }
            }
        }
        (reference, frames)
    }

    /// Largest error of `map` over the part of the reference that frame `turn` shows.
    fn worst_error(
        lens: &Lens,
        turn: &Matrix3<f64>,
        map: impl Fn(f64, f64) -> Option<(f64, f64)>,
    ) -> f64 {
        let mut worst = 0.0f64;
        for (i, j) in (0..=20).flat_map(|i| (0..=20).map(move |j| (i, j))) {
            let (x, y) = ((W - 1) as f64 * i as f64 / 20.0, (H - 1) as f64 * j as f64 / 20.0);
            let Some((u, v)) = lens.project(&(turn * lens.direction(x, y))) else { continue };
            if u >= 0.0 && v >= 0.0 && u <= (W - 1) as f64 && v <= (H - 1) as f64 {
                let error = map(x, y).map_or(f64::INFINITY, |p| (p.0 - u).hypot(p.1 - v));
                worst = worst.max(error);
            }
        }
        worst
    }

    #[test]
    fn a_pixel_survives_the_round_trip() {
        for lens in lenses() {
            let error = worst_error(&lens, &Matrix3::identity(), |x, y| Some((x, y)));
            assert!(error < 0.01, "{error} px for {:?}", lens.radial);
        }
    }

    #[test]
    fn what_the_lens_cannot_see_has_no_pixel() {
        let lens = &lenses()[0];
        assert!(lens.project(&Vector3::new(0.0, 0.0, -1.0)).is_none());
        assert!(lens.project(&Vector3::new(1.0, 0.0, 0.0)).is_none());
        assert!(lens.project(&Vector3::new(50.0, 0.0, 1.0)).is_none());
        let folded = Lens::new(2000.0, (1500.0, 1000.0), [-0.9, 0.0, 0.0], 1800.0);
        assert!(folded.is_none(), "the image would fold over");
        assert!(Lens::new(f64::NAN, (0.0, 0.0), [0.0; 3], 1800.0).is_none());
        assert!(Lens::new(1e-320, (0.0, 0.0), [0.0; 3], 1800.0).is_none());
        assert!(Lens::new(2000.0, (0.0, 0.0), [1e200, 0.0, 0.0], 1800.0).is_none());
        assert!(lens.project(&Vector3::new(f64::NAN, 0.0, 1.0)).is_none());
        assert!(lens.project(&Vector3::new(0.0, 0.0, f64::NAN)).is_none());
    }

    #[test]
    fn fit_lens_finds_the_camera_from_stars() {
        for (n, truth) in lenses().iter().enumerate() {
            let step = if n == 3 { 0.6 } else { 3.0 };
            let (reference, frames) = sequence(truth, 4, step);
            assert!(frames.len() >= 6, "lens {n}: only {} frames aligned", frames.len());
            let (at, frames): (Vec<f64>, Vec<_>) = frames.into_iter().unzip();
            let found = fit_lens(&reference, &frames, W, H).expect("a lens");
            let found = Arc::new(found);
            for (k, frame) in at.iter().zip(&frames) {
                let pairs = crate::align::pair_stars(&reference, &frame.stars, 4.0, |x, y| {
                    truth.project(&(turn(*k, step) * truth.direction(x, y)))
                });
                let pairs: Vec<_> =
                    pairs.iter().map(|&(r, s)| (&reference[r], &frame.stars[s])).collect();
                let warp = LensWarp::fit(&found, &pairs).unwrap();
                let error = worst_error(truth, &turn(*k, step), |x, y| warp.map(x, y));
                assert!(error < 1.0, "lens {n}, frame {k}: {error:.2} px off");
            }
        }
    }

    #[test]
    fn too_little_to_go_on_gives_no_lens() {
        let truth = &lenses()[0];
        let (reference, frames) = sequence(truth, 4, 3.0);
        let mut frames: Vec<_> = frames.into_iter().map(|(_, f)| f).collect();
        assert!(fit_lens(&reference, &[], W, H).is_none());
        assert!(fit_lens(&[], &frames, W, H).is_none());
        frames.truncate(2);
        assert!(fit_lens(&reference, &frames, W, H).is_none(), "two frames");

        let (reference, frames) = sequence(truth, 4, 0.05);
        let frames: Vec<_> = frames.into_iter().map(|(_, f)| f).collect();
        assert!(fit_lens(&reference, &frames, W, H).is_none(), "the sky hardly moved");
    }

    #[test]
    fn odd_star_lists_do_not_panic() {
        let truth = &lenses()[0];
        let (reference, frames) = sequence(truth, 4, 3.0);
        let mut frames: Vec<_> = frames.into_iter().map(|(_, f)| f).collect();
        for (w, h) in [(0, 0), (1, 1)] {
            fit_lens(&reference, &frames, w, h);
        }
        // Every star in one spot, in the reference and in the frames.
        let spot = vec![reference[0]; 200];
        frames.iter_mut().for_each(|f| f.stars = spot.clone());
        fit_lens(&spot, &frames, W, H);
    }

    #[test]
    fn cloudy_frames_do_not_cost_the_lens() {
        let truth = &lenses()[0];
        let (reference, frames) = sequence(truth, 4, 3.0);
        let mut frames: Vec<_> = frames.into_iter().map(|(_, f)| f).collect();
        frames[1].stars.truncate(8);
        // As many stars as ever, but not the ones of the sky.
        let mut unit = random(99);
        for s in &mut frames[2].stars {
            (s.x, s.y) = ((unit() * W as f64) as f32, (unit() * H as f64) as f32);
        }
        let found = fit_lens(&reference, &frames, W, H).expect("a lens");
        assert!((found.focal / truth.focal - 1.0).abs() < 0.02, "{}", found.focal);
    }

    #[test]
    fn a_calibrated_aligner_follows_the_corners() {
        let truth = &lenses()[1];
        let (reference, frames) = sequence(truth, 4, 3.0);
        let frames: Vec<_> = frames.into_iter().map(|(_, f)| f).collect();
        let error = |aligner: &mut GuidedAligner, k: f64| {
            let now = turn(k, 3.0);
            let tf = aligner.align(visible(truth, &now, 500 + k as u64)).expect("aligned");
            worst_error(truth, &now, |x, y| {
                let (x, y) = tf.map_point(x as f32, y as f32);
                Some((x as f64, y as f64))
            })
        };
        let mut plain = GuidedAligner::new(&reference, W, H, AlignConfig::default());
        let mut lens = GuidedAligner::new(&reference, W, H, AlignConfig::default());
        assert!(lens.calibrate(&frames));
        for k in 1..=5 {
            let (before, after) = (error(&mut plain, k as f64), error(&mut lens, k as f64));
            assert!(after < 1.5, "frame {k}: {after:.2} px off, {before:.2} without the lens");
        }
    }
}
