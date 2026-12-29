//! Blind and hinted plate solving by four-star patterns against the bundled star catalog.
//!
//! Method from astrometry.net (Lang et al. 2010) and tetra3 (Apache-2.0), via AstroMosaic R8;
//! implemented fresh.

pub mod synthetic;

use std::time::{Duration, Instant};

use nalgebra::{Matrix3, Vector3};
use serde::Serialize;

use crate::catalog::StarCatalog;
use crate::image_buf::{LinearImage, SkyMask};
use crate::star_patterns::{build_quads, chord, local_maxima, quad_bands};
use crate::stars::{detect_stars, Star, StarDetectConfig};

pub const ACCEPT_LOG_ODDS: f64 = 20.723_265_836_946_41;
pub const MIN_MATCHES: usize = 8;
pub const CODE_TOLERANCE: f64 = 0.025;
pub const ARC_TOLERANCE: f64 = 0.05;
pub const ZONE: f64 = 0.6;
pub const HORIZON_DEG: f64 = 5.0;
pub const TEST_STARS: usize = 150;
pub const QUADS_PER_BAND: usize = 3000;
pub const BUDGET_SECONDS: f64 = 10.0;
pub const MATCH_PX: f64 = 5.0;
pub const MATCH_GROWTH: f64 = 0.015;
pub const MAX_FIT_PX: f64 = 8.0;
pub const ANCHOR_FIELD_DEG: f64 = 20.0;
pub const MASK_CELL_PX: u32 = 16;
pub const SOLVE_MAX_STARS: usize = 1000;
pub const SWEEP_ARC_TOLERANCE: f64 = 0.125;
pub const SWEEP_STEP: f64 = 1.25;

const FULL_FRAME_DIAG_MM: f64 = 43.2666;
const SWEEP_MIN_MM: f64 = 10.0;
const SWEEP_MAX_MM: f64 = 135.0;
const QUAD_FIT_FRAC: f64 = 0.02;
const DEDUPE_DEG: f64 = 0.5;
/// Lens (focal + k1) refits from all matches after the first refine (spec §5.3 step 6).
const LENS_REFITS: usize = 4;
/// Matches needed before k1 is fitted; below it only the focal length is refit.
const K1_MIN_MATCHES: usize = 60;
/// Largest plausible |k1| (normalised division model); larger fits are rejected.
const K1_MAX: f64 = 0.5;
/// Largest principal-point shift a lens refit may report, as a fraction of the shorter image side.
const PP_MAX_SHIFT_FRACTION: f64 = 0.05;
const MIN_CROP_STARS: usize = 6;
const REASON_TOO_FEW: &str = "Too few stars in the usable sky area.";
const REASON_TIMEOUT: &str = "The pattern search ran out of time.";
const REASON_NO_FOCAL: &str = "No focal length given and the focal sweep is off.";
const REASON_NOT_FOUND: &str = "No star pattern matched the catalog.";
const REASON_HINT_FAILED: &str = "hint did not verify";

/// Pinhole camera with radial distortion (`x` right, `y` down, `z` forward; right-handed).
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct SolveCamera {
    pub width: u32,
    pub height: u32,
    pub focal_px: f64,
    pub k1: f64,
    /// Principal-point shift from the image centre, in pixels (x right, y down).
    pub pp_shift: (f64, f64),
}

impl SolveCamera {
    /// Pixel centre of the image (independent of the principal-point shift).
    pub fn image_center(&self) -> (f64, f64) {
        ((self.width as f64 - 1.0) * 0.5, (self.height as f64 - 1.0) * 0.5)
    }

    /// Principal point: the image centre plus `pp_shift`; the centre of the distortion model.
    pub fn principal_point(&self) -> (f64, f64) {
        let (cx, cy) = self.image_center();
        (cx + self.pp_shift.0, cy + self.pp_shift.1)
    }

    /// Unit ray of pixel `(x, y)`.
    pub fn ray(&self, x: f64, y: f64) -> [f64; 3] {
        let (cx, cy) = self.principal_point();
        let u = (x - cx) / self.focal_px;
        let v = (y - cy) / self.focal_px;
        let r2 = u * u + v * v;
        let denom = 1.0 + self.k1 * r2;
        let ux = u / denom;
        let uy = v / denom;
        let norm = (ux * ux + uy * uy + 1.0).sqrt();
        [ux / norm, uy / norm, 1.0 / norm]
    }

    /// Inverse of `ray`. Returns `None` when `v[2] <= 0`, non-finite, or inversion does not converge.
    pub fn project(&self, v: [f64; 3]) -> Option<(f64, f64)> {
        if !v[0].is_finite() || !v[1].is_finite() || !v[2].is_finite() || v[2] <= 0.0 {
            return None;
        }
        let up = v[0] / v[2];
        let vp = v[1] / v[2];
        let ru = up.hypot(vp);
        if !ru.is_finite() {
            return None;
        }
        let (cx, cy) = self.principal_point();
        if ru == 0.0 {
            return Some((cx, cy));
        }
        let mut rd = ru;
        let mut converged = false;
        for _ in 0..20 {
            let rd2 = rd * rd;
            let denom = 1.0 + self.k1 * rd2;
            if denom == 0.0 || !denom.is_finite() {
                return None;
            }
            let f = rd / denom - ru;
            let df = (1.0 - self.k1 * rd2) / (denom * denom);
            if df == 0.0 || !df.is_finite() {
                return None;
            }
            let step = f / df;
            rd -= step;
            if !rd.is_finite() {
                return None;
            }
            if step.abs() <= 1e-14 {
                converged = true;
                break;
            }
        }
        if !converged {
            return None;
        }
        let scale = self.focal_px * (rd / ru);
        Some((cx + scale * up, cy + scale * vp))
    }

    pub fn with_focal(&self, focal_px: f64) -> Self {
        Self { focal_px, ..*self }
    }
}

pub fn focal_px(focal_mm: f64, pitch_um: f64) -> f64 {
    focal_mm / pitch_um * 1000.0
}

fn normalize_unit(v: [f64; 3]) -> Option<Vector3<f64>> {
    if !v[0].is_finite() || !v[1].is_finite() || !v[2].is_finite() {
        return None;
    }
    let norm = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if norm == 0.0 || !norm.is_finite() {
        return None;
    }
    Some(Vector3::new(v[0] / norm, v[1] / norm, v[2] / norm))
}

/// Proper rotation `R` minimising `Σ|R·image_i − sky_i|²` (camera to sky), `det(R) = +1`,
/// and the RMS angular residual in radians. Ported from AstroMosaic `geometry/camera.py::fit_rotation`.
pub fn fit_rotation(image: &[[f64; 3]], sky: &[[f64; 3]]) -> Option<(Matrix3<f64>, f64)> {
    if image.len() != sky.len() {
        return None;
    }
    let mut pairs = Vec::with_capacity(image.len());
    for (&im, &sk) in image.iter().zip(sky.iter()) {
        if let (Some(a), Some(b)) = (normalize_unit(im), normalize_unit(sk)) {
            pairs.push((a, b));
        }
    }
    if pairs.len() < 3 {
        return None;
    }
    let mut h = Matrix3::<f64>::zeros();
    for (a, b) in &pairs {
        h += a * b.transpose();
    }
    let svd = h.svd(true, true);
    let u = svd.u?;
    let v_t = svd.v_t?;
    let v = v_t.transpose();
    let u_t = u.transpose();
    let sign = if (v * u_t).determinant() < 0.0 {
        -1.0
    } else {
        1.0
    };
    let d = Matrix3::from_diagonal(&Vector3::new(1.0, 1.0, sign));
    let rot = v * d * u_t;
    let mut sum_sq = 0.0;
    for (a, b) in &pairs {
        let ra = rot * a;
        let angle = ra.cross(b).norm().atan2(ra.dot(b));
        sum_sq += angle * angle;
    }
    let rms = (sum_sq / pairs.len() as f64).sqrt();
    Some((rot, rms))
}

fn log_add_exp(a: f64, b: f64) -> f64 {
    if a == f64::NEG_INFINITY {
        return b;
    }
    if b == f64::NEG_INFINITY {
        return a;
    }
    let (hi, lo) = if a >= b { (a, b) } else { (b, a) };
    hi + (lo - hi).exp().ln_1p()
}

/// `ln P(X > k_minus_1)` for `X ~ Poisson(lambda)` (`scipy.stats.poisson.logsf`).
pub fn poisson_log_sf(k_minus_1: i64, lambda: f64) -> f64 {
    if k_minus_1 < 0 {
        return 0.0;
    }
    if lambda <= 0.0 {
        return f64::NEG_INFINITY;
    }
    let k0 = k_minus_1 + 1;
    let ln_lambda = lambda.ln();
    if (k0 as f64) <= lambda {
        let mut log_term = -lambda;
        let mut log_sum = log_term;
        for k in 1..=k_minus_1 {
            log_term += ln_lambda - (k as f64).ln();
            log_sum = log_add_exp(log_sum, log_term);
        }
        let cdf = log_sum.exp().min(1.0);
        return (-cdf).ln_1p();
    }
    let mut ln_fact = 0.0;
    for i in 2..=k0 {
        ln_fact += (i as f64).ln();
    }
    let mut log_term = (k0 as f64) * ln_lambda - lambda - ln_fact;
    let mut log_sum = log_term;
    let ln_stop = 1e-17_f64.ln();
    for step in 1..=100_000_i64 {
        let k = k0 + step;
        log_term += ln_lambda - (k as f64).ln();
        log_sum = log_add_exp(log_sum, log_term);
        if (k as f64) > lambda && (log_term - log_sum) < ln_stop {
            break;
        }
    }
    log_sum
}

/// Stars for solving: high cap so spatial bucketing does not drop bright stars, then flux-sorted and truncated.
pub fn detect_for_solve(img: &LinearImage, mask: Option<&SkyMask>) -> Vec<Star> {
    let cfg = StarDetectConfig {
        max_stars: 100_000,
        ..StarDetectConfig::default()
    };
    let mut stars = detect_stars(img, mask, &cfg);
    stars.sort_by(|a, b| b.flux.total_cmp(&a.flux));
    stars.truncate(SOLVE_MAX_STARS);
    for star in &mut stars {
        if let Some((x, y)) = recentroid(img, star.x as f64, star.y as f64) {
            star.x = x as f32;
            star.y = y as f32;
        }
    }
    stars
}

/// Half size of the re-centroid window: wide enough for saturated and trailed bright stars,
/// which the detector's 5x5 window truncates toward the peak pixel.
const RECENTROID_HALF: i64 = 7;
/// The local background is the median of the square ring at this distance.
const RECENTROID_RING: i64 = 10;

/// Background-subtracted intensity-weighted centroid of the luminance in a
/// `(2·RECENTROID_HALF+1)²` window, re-centred twice. None near the border or without signal.
fn recentroid(img: &LinearImage, x0: f64, y0: f64) -> Option<(f64, f64)> {
    let w = img.width as i64;
    let h = img.height as i64;
    let lum = |x: i64, y: i64| -> f64 {
        let i = ((y * w + x) * 3) as usize;
        (img.data[i] as f64 + img.data[i + 1] as f64 + img.data[i + 2] as f64) / 3.0
    };
    let (mut cx, mut cy) = (x0, y0);
    for _ in 0..2 {
        let (ix, iy) = (cx.round() as i64, cy.round() as i64);
        if ix - RECENTROID_RING < 0 || iy - RECENTROID_RING < 0 || ix + RECENTROID_RING >= w || iy + RECENTROID_RING >= h {
            return None;
        }
        let mut ring = Vec::with_capacity((8 * RECENTROID_RING) as usize);
        for d in -RECENTROID_RING..RECENTROID_RING {
            ring.push(lum(ix + d, iy - RECENTROID_RING));
            ring.push(lum(ix + RECENTROID_RING, iy + d));
            ring.push(lum(ix - d, iy + RECENTROID_RING));
            ring.push(lum(ix - RECENTROID_RING, iy - d));
        }
        ring.sort_by(f64::total_cmp);
        let bg = ring[ring.len() / 2];
        let (mut sw, mut sx, mut sy) = (0.0_f64, 0.0_f64, 0.0_f64);
        for dy in -RECENTROID_HALF..=RECENTROID_HALF {
            for dx in -RECENTROID_HALF..=RECENTROID_HALF {
                let v = lum(ix + dx, iy + dy) - bg;
                if v > 0.0 {
                    sw += v;
                    sx += v * (ix + dx) as f64;
                    sy += v * (iy + dy) as f64;
                }
            }
        }
        if sw <= 0.0 {
            return None;
        }
        (cx, cy) = (sx / sw, sy / sw);
    }
    Some((cx, cy))
}

/// For each star `(x, y)`, whether it lies inside the radial zone and far enough from ground mask cells.
pub(crate) fn pattern_zone(
    xs: &[f64],
    ys: &[f64],
    camera: &SolveCamera,
    mask: Option<&SkyMask>,
) -> Vec<bool> {
    let n = xs.len().min(ys.len());
    if camera.width == 0 || camera.height == 0 {
        return vec![false; n];
    }
    let (cx, cy) = camera.image_center();
    let max_r = ZONE * (camera.width as f64).hypot(camera.height as f64) * 0.5;
    let min_dist_px = HORIZON_DEG.to_radians() * camera.focal_px;

    let cell_px = MASK_CELL_PX as usize;
    let w = camera.width as usize;
    let h = camera.height as usize;
    let gw = w.div_ceil(cell_px);
    let gh = h.div_ceil(cell_px);

    let grid = mask.and_then(|m| {
        if m.width == 0 || m.height == 0 || m.alpha.len() != (m.width as usize) * (m.height as usize) {
            return None;
        }
        let mw = m.width as usize;
        let mh = m.height as usize;
        let same_size = mw == w && mh == h;
        let mut is_sky = vec![false; gw * gh];
        for gy in 0..gh {
            let y0 = gy * cell_px;
            let y1 = (y0 + cell_px).min(h);
            for gx in 0..gw {
                let x0 = gx * cell_px;
                let x1 = (x0 + cell_px).min(w);
                let mut sum = 0.0_f64;
                let mut count = 0usize;
                for y in y0..y1 {
                    let my = if same_size {
                        y
                    } else {
                        ((y as f64 * mh as f64 / h as f64).floor() as usize).min(mh - 1)
                    };
                    let row = my * mw;
                    for x in x0..x1 {
                        let mx = if same_size {
                            x
                        } else {
                            ((x as f64 * mw as f64 / w as f64).floor() as usize).min(mw - 1)
                        };
                        sum += m.alpha[row + mx] as f64;
                        count += 1;
                    }
                }
                is_sky[gy * gw + gx] = count > 0 && (sum / count as f64) >= 0.5;
            }
        }
        let mut boundary = Vec::new();
        for gy in 0..gh {
            for gx in 0..gw {
                if is_sky[gy * gw + gx] {
                    continue;
                }
                let mut touches_sky = false;
                let ny0 = gy.saturating_sub(1);
                let ny1 = (gy + 1).min(gh - 1);
                let nx0 = gx.saturating_sub(1);
                let nx1 = (gx + 1).min(gw - 1);
                'nbr: for ny in ny0..=ny1 {
                    for nx in nx0..=nx1 {
                        if is_sky[ny * gw + nx] {
                            touches_sky = true;
                            break 'nbr;
                        }
                    }
                }
                if touches_sky {
                    boundary.push((gx as i64, gy as i64));
                }
            }
        }
        if is_sky.iter().all(|&s| s) {
            None
        } else {
            Some((is_sky, boundary))
        }
    });

    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let x = xs[i];
        let y = ys[i];
        if !x.is_finite() || !y.is_finite() || (x - cx).hypot(y - cy) > max_r {
            out.push(false);
            continue;
        }
        let ok = match &grid {
            None => true,
            Some((is_sky, boundary)) => {
                let sx = (x / cell_px as f64).floor().clamp(0.0, (gw - 1) as f64) as usize;
                let sy = (y / cell_px as f64).floor().clamp(0.0, (gh - 1) as f64) as usize;
                if !is_sky[sy * gw + sx] {
                    0.0 >= min_dist_px
                } else {
                    let sxi = sx as i64;
                    let syi = sy as i64;
                    let min_d2 = boundary
                        .iter()
                        .map(|&(bx, by)| (sxi - bx) * (sxi - bx) + (syi - by) * (syi - by))
                        .min()
                        .unwrap_or(0);
                    (min_d2 as f64).sqrt() * MASK_CELL_PX as f64 >= min_dist_px
                }
            }
        };
        out.push(ok);
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Central anchor crop matching AstroMosaic `alignment/anchors.py::central_crop`.
pub fn central_crop(camera: &SolveCamera) -> Region {
    let w = camera.width;
    let h = camera.height;
    let long = w.max(h) as f64;
    let size = (2.0 * camera.focal_px * (ANCHOR_FIELD_DEG.to_radians() * 0.5).tan())
        .round_ties_even()
        .clamp(0.0, long);
    let width = ((size * w as f64 / long).round_ties_even() as u32).min(w);
    let height = ((size * h as f64 / long).round_ties_even() as u32).min(h);
    let (px, py) = camera.image_center();
    let x = (px - width as f64 * 0.5)
        .round_ties_even()
        .clamp(0.0, (w - width) as f64) as u32;
    let y = (py - height as f64 * 0.5)
        .round_ties_even()
        .clamp(0.0, (h - height) as f64) as u32;
    Region {
        x,
        y,
        width,
        height,
    }
}

pub fn radec_to_vector(ra_deg: f64, dec_deg: f64) -> [f64; 3] {
    let (sr, cr) = ra_deg.to_radians().sin_cos();
    let (sd, cd) = dec_deg.to_radians().sin_cos();
    [cd * cr, cd * sr, sd]
}

pub fn vector_to_radec(v: [f64; 3]) -> (f64, f64) {
    let norm = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    let (x, y, z) = if norm > 0.0 && norm.is_finite() {
        (v[0] / norm, v[1] / norm, (v[2] / norm).clamp(-1.0, 1.0))
    } else {
        (v[0], v[1], v[2].clamp(-1.0, 1.0))
    };
    let ra = y.atan2(x).to_degrees().rem_euclid(360.0);
    let ra = if ra >= 360.0 { 0.0 } else { ra };
    let dec = z.asin().to_degrees();
    (ra, dec)
}

fn north_east(ra_deg: f64, dec_deg: f64, c: Vector3<f64>) -> (Vector3<f64>, Vector3<f64>) {
    if dec_deg.abs() >= 89.999 {
        // Same handedness as off the pole (e = n × c): north is +y projected onto the tangent plane.
        let helper = Vector3::new(0.0, 1.0, 0.0);
        let n = (helper - c * helper.dot(&c)).normalize();
        let e = n.cross(&c).normalize();
        (n, e)
    } else {
        let (sr, cr) = ra_deg.to_radians().sin_cos();
        let (sd, cd) = dec_deg.to_radians().sin_cos();
        let n = Vector3::new(-sd * cr, -sd * sr, cd);
        let e = Vector3::new(-sr, cr, 0.0);
        (n, e)
    }
}

/// Camera-to-sky rotation whose optical axis (`+z`) points at `(ra_deg, dec_deg)` and whose
/// image "up" (`-y`) is rotated `roll_deg` from celestial north toward east.
/// At the poles (`|dec| >= 89.999°`), north is `+y` projected onto the tangent plane and east is `n × c`.
pub fn rotation_looking_at(ra_deg: f64, dec_deg: f64, roll_deg: f64) -> Matrix3<f64> {
    let c = Vector3::from(radec_to_vector(ra_deg, dec_deg));
    let (n, e) = north_east(ra_deg, dec_deg, c);
    let (sroll, croll) = roll_deg.to_radians().sin_cos();
    let up = (croll * n + sroll * e).normalize();
    let col_z = c;
    let col_y = -up;
    let col_x = col_y.cross(&col_z).normalize();
    Matrix3::from_columns(&[col_x, col_y, col_z])
}

/// Angle in degrees between two rotations: `acos(clamp((trace(Aᵀ·B) − 1)/2, −1, 1))`.
pub fn rotation_angle_deg(a: &Matrix3<f64>, b: &Matrix3<f64>) -> f64 {
    let tr = (a.transpose() * b).trace();
    ((tr - 1.0) * 0.5).clamp(-1.0, 1.0).acos().to_degrees()
}

pub struct SolveInput<'a> {
    pub stars: &'a [Star],
    pub width: u32,
    pub height: u32,
    pub mask: Option<&'a SkyMask>,
    pub focal_px: Option<f64>,
    pub pitch_um: Option<f64>,
    pub epoch: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocalSweep {
    Off,
    Auto,
}

#[derive(Clone, Debug)]
pub struct SolveOptions {
    pub budget: Duration,
    pub focal_sweep: FocalSweep,
    pub hint: Option<Matrix3<f64>>,
    /// Lens to start a hinted solve from, `(k1, pp_shift)`, usually the previous window's
    /// solution; `None` starts from `k1 = 0` and no shift.
    pub hint_lens: Option<(f64, (f64, f64))>,
}

impl Default for SolveOptions {
    fn default() -> Self {
        Self {
            budget: Duration::from_secs_f64(BUDGET_SECONDS),
            focal_sweep: FocalSweep::Auto,
            hint: None,
            hint_lens: None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct PlateSolution {
    pub rotation: [[f64; 3]; 3],
    pub focal_px: f64,
    pub k1: f64,
    /// Principal-point shift from the image centre in pixels (x right, y down).
    pub pp_shift_px: (f64, f64),
    pub center_ra_deg: f64,
    pub center_dec_deg: f64,
    pub roll_deg: f64,
    pub fov_deg: (f64, f64),
    pub matched: usize,
    pub log_odds: f64,
    pub fit_px: f64,
    pub residual_p95_px: f64,
    pub catalog_version: String,
    pub hinted: bool,
    pub tried: usize,
    pub elapsed_ms: u64,
}

impl PlateSolution {
    pub fn rotation_matrix(&self) -> Matrix3<f64> {
        Matrix3::from_rows(&[
            self.rotation[0].into(),
            self.rotation[1].into(),
            self.rotation[2].into(),
        ])
    }
}

/// FITS WCS cards (gnomonic projection, ICRS) of `sol` for the saved picture: a frame of
/// `width` x `height` pixels turned by `orientation` and stored bottom row first.
/// Radial distortion is not encoded. Conventions: Greisen & Calabretta 2002 (WCS Paper I),
/// Calabretta & Greisen 2002 (Paper II).
pub fn wcs_cards(
    sol: &PlateSolution,
    width: u32,
    height: u32,
    orientation: crate::transform::Orientation,
    crop: Option<crate::crop::PxRect>,
) -> Vec<(String, crate::fits::FitsValue)> {
    use crate::fits::FitsValue::{Float, Str};
    let camera = SolveCamera {
        width,
        height,
        focal_px: sol.focal_px,
        k1: sol.k1,
        pp_shift: sol.pp_shift_px,
    };
    let rot = sol.rotation_matrix();
    let axis = rot * Vector3::new(0.0, 0.0, 1.0);
    let (ra, dec) = vector_to_radec(axis.into());
    // East and north at CRVAL. The plain formulas also hold at the pole, for the RA written.
    let (sr, cr) = ra.to_radians().sin_cos();
    let (sd, cd) = dec.to_radians().sin_cos();
    let east = Vector3::new(-sr, cr, 0.0);
    let north = Vector3::new(-sd * cr, -sd * sr, cd);

    // Saved picture -> camera frame, from the images of the origin and its two neighbours.
    let map = |x: u32, y: u32| {
        let (sx, sy) = orientation.dst_to_src_px(x, y, width, height);
        (sx as f64, sy as f64)
    };
    let origin = map(0, 0);
    let (px, py) = (map(1, 0), map(0, 1));
    let step_x = (px.0 - origin.0, px.1 - origin.1);
    let step_y = (py.0 - origin.0, py.1 - origin.1);
    let pp = camera.principal_point();
    let rel = (pp.0 - origin.0, pp.1 - origin.1);
    // First column and one past the last row of the saved part.
    let (left, bottom) = match crop {
        Some(p) => (p.x as f64, (p.y + p.h) as f64),
        None => (0.0, orientation.output_dimensions(width, height).1 as f64),
    };
    let crpix1 = rel.0 * step_x.0 + rel.1 * step_x.1 + 1.0 - left;
    let crpix2 = bottom - (rel.0 * step_y.0 + rel.1 * step_y.1);

    let k = (1.0 / sol.focal_px).to_degrees();
    let along_x = rot * Vector3::new(step_x.0, step_x.1, 0.0) * k;
    let along_y = rot * Vector3::new(step_y.0, step_y.1, 0.0) * -k; // FITS rows count upwards
    let f = |key: &str, v: f64| (key.to_string(), Float(v));
    let s = |key: &str, v: &str| (key.to_string(), Str(v.to_string()));
    vec![
        s("CTYPE1", "RA---TAN"),
        s("CTYPE2", "DEC--TAN"),
        s("CUNIT1", "deg"),
        s("CUNIT2", "deg"),
        f("CRPIX1", crpix1),
        f("CRPIX2", crpix2),
        f("CRVAL1", ra),
        f("CRVAL2", dec),
        f("CD1_1", along_x.dot(&east)),
        f("CD1_2", along_y.dot(&east)),
        f("CD2_1", along_x.dot(&north)),
        f("CD2_2", along_y.dot(&north)),
        s("RADESYS", "ICRS"),
        f("EQUINOX", 2000.0),
        s("COMMENT", "WCS is a plain TAN fit; radial lens distortion is not encoded."),
    ]
}

#[derive(Clone, Debug, Serialize)]
pub struct SolveFailure {
    pub reason: String,
    pub best_matches: usize,
    pub best_log_odds: f64,
    pub tried: usize,
    pub elapsed_ms: u64,
}

struct Panel<'a> {
    camera: SolveCamera,
    vectors: Vec<[f64; 3]>,
    radius_px: &'a [f64],
    zone: &'a [bool],
    xs: &'a [f64],
    ys: &'a [f64],
}

impl<'a> Panel<'a> {
    fn build(
        camera: SolveCamera,
        xs: &'a [f64],
        ys: &'a [f64],
        radius_px: &'a [f64],
        zone: &'a [bool],
    ) -> Self {
        let vectors = xs
            .iter()
            .zip(ys.iter())
            .map(|(&x, &y)| camera.ray(x, y))
            .collect();
        Self {
            camera,
            vectors,
            radius_px,
            zone,
            xs,
            ys,
        }
    }
}

struct Score {
    matches: usize,
    odds: f64,
    star_idx: Vec<usize>,
    cat_idx: Vec<usize>,
}

impl Score {
    fn empty() -> Self {
        Self {
            matches: 0,
            odds: 0.0,
            star_idx: Vec::new(),
            cat_idx: Vec::new(),
        }
    }
}

struct SolveState {
    tried: usize,
    best_matches: usize,
    best_log_odds: f64,
    started: Instant,
}

impl SolveState {
    fn failure(&self, reason: &str) -> SolveFailure {
        SolveFailure {
            reason: reason.to_string(),
            best_matches: self.best_matches,
            best_log_odds: self.best_log_odds,
            tried: self.tried,
            elapsed_ms: self.started.elapsed().as_millis() as u64,
        }
    }

    fn record(&mut self, matches: usize, odds: f64) {
        if odds > self.best_log_odds {
            self.best_log_odds = odds;
            self.best_matches = matches;
        }
    }
}

fn angular_dist(a: Vector3<f64>, b: Vector3<f64>) -> f64 {
    a.cross(&b).norm().atan2(a.dot(&b))
}

fn mean_unit(vecs: &[Vector3<f64>]) -> Option<Vector3<f64>> {
    if vecs.is_empty() {
        return None;
    }
    let mut sum = Vector3::<f64>::zeros();
    for v in vecs {
        sum += v;
    }
    let norm = sum.norm();
    if norm == 0.0 || !norm.is_finite() {
        return None;
    }
    Some(sum / norm)
}

fn accept(matches: usize, odds: f64, fit_px: f64) -> bool {
    matches >= MIN_MATCHES && odds >= ACCEPT_LOG_ODDS && fit_px <= MAX_FIT_PX
}

fn score(
    panel: &Panel<'_>,
    rot: &Matrix3<f64>,
    scale: f64,
    given: usize,
    catalog: &StarCatalog,
    epoch: Option<f64>,
) -> Score {
    let test: Vec<usize> = panel
        .zone
        .iter()
        .enumerate()
        .filter_map(|(i, &ok)| ok.then_some(i))
        .take(TEST_STARS)
        .collect();
    if test.len() < MIN_MATCHES {
        return Score::empty();
    }
    let sky: Vec<Vector3<f64>> = test
        .iter()
        .map(|&i| rot * Vector3::from(panel.vectors[i]))
        .collect();
    let Some(center) = mean_unit(&sky) else {
        return Score::empty();
    };
    let reach = sky
        .iter()
        .map(|&s| angular_dist(s, center))
        .fold(0.0_f64, f64::max);
    let inv_f = 1.0 / panel.camera.focal_px;
    let tol: Vec<f64> = test
        .iter()
        .map(|&i| scale * (MATCH_PX + MATCH_GROWTH * panel.radius_px[i]) * inv_f)
        .collect();
    let tol_max = tol.iter().copied().fold(0.0_f64, f64::max);
    let search_r = reach + tol_max;
    let found = catalog.cone([center.x, center.y, center.z], search_r, Some(3 * test.len()));
    if found.is_empty() {
        return Score::empty();
    }
    let cat_sky: Vec<Vector3<f64>> = found
        .iter()
        .map(|&j| Vector3::from(catalog.vector(j, epoch)))
        .collect();
    let max_chord_sq = chord(tol_max).powi(2);
    let mut used = vec![false; found.len()];
    let mut star_idx = Vec::new();
    let mut cat_idx = Vec::new();
    for (k, &ti) in test.iter().enumerate() {
        let s = sky[k];
        let mut best_ci = 0usize;
        let mut best_d_sq = f64::INFINITY;
        for (ci, &cs) in cat_sky.iter().enumerate() {
            let d_sq = (s - cs).norm_squared();
            if d_sq < best_d_sq {
                best_d_sq = d_sq;
                best_ci = ci;
            }
        }
        let chord_i = chord(tol[k]);
        if best_d_sq <= chord_i * chord_i && best_d_sq <= max_chord_sq && !used[best_ci] {
            used[best_ci] = true;
            star_idx.push(ti);
            cat_idx.push(found[best_ci]);
        }
    }
    let matches = star_idx.len();
    let cap = 2.0 * std::f64::consts::PI * (1.0 - search_r.min(std::f64::consts::PI).cos());
    let density = if cap > 0.0 {
        found.len() as f64 / cap
    } else {
        0.0
    };
    let expected: f64 = tol
        .iter()
        .map(|&t| density * std::f64::consts::PI * t * t)
        .sum();
    let evidence = matches as i64 - given as i64;
    let odds = if evidence > 0 {
        -poisson_log_sf(evidence - 1, expected)
    } else {
        0.0
    };
    Score {
        matches,
        odds,
        star_idx,
        cat_idx,
    }
}

fn refine(
    panel: &Panel<'_>,
    rot: &Matrix3<f64>,
    given: usize,
    catalog: &StarCatalog,
    epoch: Option<f64>,
) -> (Matrix3<f64>, Score) {
    let mut cur_r = *rot;
    let mut cur = score(panel, &cur_r, 1.0, given, catalog, epoch);
    for scale in [1.0_f64, 0.5_f64] {
        if cur.matches < 3 {
            break;
        }
        let img_vecs: Vec<[f64; 3]> = cur.star_idx.iter().map(|&i| panel.vectors[i]).collect();
        let cat_vecs: Vec<[f64; 3]> = cur
            .cat_idx
            .iter()
            .map(|&j| catalog.vector(j, epoch))
            .collect();
        let Some((new_r, _)) = fit_rotation(&img_vecs, &cat_vecs) else {
            break;
        };
        cur_r = new_r;
        cur = score(panel, &cur_r, scale, given, catalog, epoch);
    }
    (cur_r, cur)
}

/// Lens fit from the matches of a rotation: focal length, radial distortion and principal-point
/// shift, with a small rotation correction.
///
/// For a catalog star in the camera frame q = Rᵀ·s its gnomonic coordinates are p = q.xy / q.z,
/// and the camera's division model (`SolveCamera::ray`) maps the measured offset d = x − c − s
/// from the principal point (image centre c plus shift s) to p = (d/f) / (1 + k1·w), w = |d|²/f².
///
/// A principal-point shift is, to first order, the same as a small rotation, so the shift is
/// only identifiable through the distortion and must be fitted jointly with the rotation:
/// with at least `K1_MIN_MATCHES` matches, Gauss-Newton on the pixel residuals over
/// (small rotation, f, k1, sx, sy). If that fails or gives an implausible lens, the linear fit
/// of (f, f·k1) at the current shift and rotation is used (x − c − s = f·p + f·k1·w·p, with w at
/// the current lens); with fewer matches only f is fitted. Returns the new camera and rotation;
/// None when the matches cannot determine the lens.
fn refit_lens(
    panel: &Panel<'_>,
    rot: &Matrix3<f64>,
    sc: &Score,
    catalog: &StarCatalog,
    epoch: Option<f64>,
) -> Option<(SolveCamera, Matrix3<f64>)> {
    if sc.matches < MIN_MATCHES {
        return None;
    }
    let cam = panel.camera;
    let (cx, cy) = cam.principal_point();
    let rt = rot.transpose();
    let f_cur = cam.focal_px;
    // Per match: camera-frame catalog vector q, pixel (x, y), and w at the current lens.
    let mut rows: Vec<(Vector3<f64>, f64, f64, f64)> = Vec::with_capacity(sc.star_idx.len());
    for (&si, &ci) in sc.star_idx.iter().zip(sc.cat_idx.iter()) {
        let q = rt * Vector3::from(catalog.vector(ci, epoch));
        if q.z <= 1e-9 {
            continue;
        }
        let (x, y) = (panel.xs[si], panel.ys[si]);
        let (dx, dy) = (x - cx, y - cy);
        rows.push((q, x, y, (dx * dx + dy * dy) / (f_cur * f_cur)));
    }
    let with = |focal_px: f64, k1: f64, pp_shift: (f64, f64)| SolveCamera {
        focal_px,
        k1,
        pp_shift,
        ..cam
    };
    let plausible = |c: &SolveCamera| {
        let limit = PP_MAX_SHIFT_FRACTION * c.width.min(c.height) as f64;
        c.focal_px.is_finite()
            && c.focal_px > 0.0
            && c.k1.is_finite()
            && c.k1.abs() <= K1_MAX
            && c.pp_shift.0.is_finite()
            && c.pp_shift.1.is_finite()
            && c.pp_shift.0.hypot(c.pp_shift.1) <= limit
    };
    // Linear fit at the current shift and rotation over the columns [p, w·p] (or [(1+k1·w)·p]).
    let linear = |fit_k1: bool| -> Option<SolveCamera> {
        let n = if fit_k1 { 2 } else { 1 };
        let mut ata = nalgebra::DMatrix::<f64>::zeros(n, n);
        let mut atb = nalgebra::DVector::<f64>::zeros(n);
        for (q, x, y, w) in &rows {
            let p = [q.x / q.z, q.y / q.z];
            let d = [x - cx, y - cy];
            for axis in 0..2 {
                let a = if fit_k1 {
                    [p[axis], w * p[axis]]
                } else {
                    [(1.0 + cam.k1 * w) * p[axis], 0.0]
                };
                for i in 0..n {
                    atb[i] += a[i] * d[axis];
                    for j in 0..n {
                        ata[(i, j)] += a[i] * a[j];
                    }
                }
            }
        }
        let x = ata.lu().solve(&atb)?;
        let c = if fit_k1 {
            with(x[0], x[1] / x[0], cam.pp_shift)
        } else {
            with(x[0], cam.k1, cam.pp_shift)
        };
        plausible(&c).then_some(c)
    };
    if sc.matches < K1_MIN_MATCHES {
        return linear(false).map(|c| (c, *rot));
    }
    joint_lens_fit(&rows, &cam, rot)
        .filter(|(c, _)| plausible(c))
        .or_else(|| linear(true).map(|c| (c, *rot)))
        .or_else(|| linear(false).map(|c| (c, *rot)))
}

/// Gauss-Newton over (small camera rotation ω, f, k1, sx, sy) on the pixel residuals of the
/// matched pairs (q in the current camera frame, measured x, y), numeric Jacobian.
/// The new rotation is R·Eᵀ with E = exp(ω), so the camera-frame vectors become E·q.
fn joint_lens_fit(
    rows: &[(Vector3<f64>, f64, f64, f64)],
    cam: &SolveCamera,
    rot: &Matrix3<f64>,
) -> Option<(SolveCamera, Matrix3<f64>)> {
    const PARAMS: usize = 7;
    const ITERATIONS: usize = 12;
    let camera_of = |p: &[f64; PARAMS]| SolveCamera {
        focal_px: p[3],
        k1: p[4],
        pp_shift: (p[5], p[6]),
        ..*cam
    };
    let residuals = |p: &[f64; PARAMS]| -> Option<Vec<f64>> {
        let e = nalgebra::Rotation3::new(Vector3::new(p[0], p[1], p[2]));
        let c = camera_of(p);
        let mut out = Vec::with_capacity(rows.len() * 2);
        for (q, x, y, _) in rows {
            let v = e * q;
            let (px, py) = c.project([v.x, v.y, v.z])?;
            out.push(x - px);
            out.push(y - py);
        }
        Some(out)
    };
    let sq = |r: &[f64]| r.iter().map(|v| v * v).sum::<f64>();
    let mut p = [0.0, 0.0, 0.0, cam.focal_px, cam.k1, cam.pp_shift.0, cam.pp_shift.1];
    let mut r0 = residuals(&p)?;
    let mut cost = sq(&r0);
    for _ in 0..ITERATIONS {
        let mut j = nalgebra::DMatrix::<f64>::zeros(r0.len(), PARAMS);
        for k in 0..PARAMS {
            let h = match k {
                0..=2 => 1e-7,
                3 => 1e-4 * p[3],
                4 => 1e-5,
                _ => 1e-2,
            };
            let mut q = p;
            q[k] += h;
            let r1 = residuals(&q)?;
            for i in 0..r0.len() {
                j[(i, k)] = (r1[i] - r0[i]) / h;
            }
        }
        let r = nalgebra::DVector::from_column_slice(&r0);
        let step = (j.transpose() * &j).lu().solve(&(j.transpose() * &r))?;
        let mut next = p;
        for k in 0..PARAMS {
            next[k] -= step[k];
        }
        let Some(r_next) = residuals(&next) else { break };
        let next_cost = sq(&r_next);
        if !next_cost.is_finite() || next_cost >= cost {
            break;
        }
        let converged = cost - next_cost <= 1e-9 * cost;
        p = next;
        r0 = r_next;
        cost = next_cost;
        if converged {
            break;
        }
    }
    let e = nalgebra::Rotation3::new(Vector3::new(p[0], p[1], p[2]));
    Some((camera_of(&p), rot * e.matrix().transpose()))
}

/// RMS angular residual over all matches, in pixels at the camera's focal length.
fn rms_all_px(
    panel: &Panel<'_>,
    rot: &Matrix3<f64>,
    sc: &Score,
    catalog: &StarCatalog,
    epoch: Option<f64>,
) -> f64 {
    if sc.star_idx.is_empty() {
        return f64::INFINITY;
    }
    let sum: f64 = sc
        .star_idx
        .iter()
        .zip(sc.cat_idx.iter())
        .map(|(&si, &ci)| {
            let e = angular_dist(
                rot * Vector3::from(panel.vectors[si]),
                Vector3::from(catalog.vector(ci, epoch)),
            );
            e * e
        })
        .sum();
    (sum / sc.star_idx.len() as f64).sqrt() * panel.camera.focal_px
}

/// One refined candidate: camera, rotation, score, fit and P95 in pixels.
struct Refined {
    camera: SolveCamera,
    rot: Matrix3<f64>,
    score: Score,
    fit_px: f64,
    p95_px: f64,
    rms_px: f64,
}

/// Refine the rotation at the panel's lens, then refit focal length, k1 and the principal-point
/// shift from all matches (`refit_lens`) and refine again (spec §5.3 step 6), up to `LENS_REFITS` times while the RMS over all matches
/// improves and the candidate is still accepted.
#[allow(clippy::too_many_arguments)]
fn refine_with_lens(
    panel: &Panel<'_>,
    rot: &Matrix3<f64>,
    given: usize,
    xs: &[f64],
    ys: &[f64],
    radius_px: &[f64],
    zone: &[bool],
    catalog: &StarCatalog,
    epoch: Option<f64>,
) -> Refined {
    let (r0, s0) = refine(panel, rot, given, catalog, epoch);
    let (fit0, p950) = fit_and_p95(panel, &r0, &s0.star_idx, &s0.cat_idx, catalog, epoch);
    let rms0 = rms_all_px(panel, &r0, &s0, catalog, epoch);
    let mut best = Refined {
        camera: panel.camera,
        rot: r0,
        score: s0,
        fit_px: fit0,
        p95_px: p950,
        rms_px: rms0,
    };
    for _ in 0..LENS_REFITS {
        let cur_panel = Panel::build(best.camera, xs, ys, radius_px, zone);
        let Some((cam, rot_new)) = refit_lens(&cur_panel, &best.rot, &best.score, catalog, epoch)
        else {
            break;
        };
        let p = Panel::build(cam, xs, ys, radius_px, zone);
        let (r, sc) = refine(&p, &rot_new, given, catalog, epoch);
        let (fit, p95) = fit_and_p95(&p, &r, &sc.star_idx, &sc.cat_idx, catalog, epoch);
        let rms = rms_all_px(&p, &r, &sc, catalog, epoch);
        if !(accept(sc.matches, sc.odds, fit) && rms < best.rms_px) {
            break;
        }
        best = Refined {
            camera: cam,
            rot: r,
            score: sc,
            fit_px: fit,
            p95_px: p95,
            rms_px: rms,
        };
    }
    best
}

fn fit_and_p95(
    panel: &Panel<'_>,
    rot: &Matrix3<f64>,
    star_idx: &[usize],
    cat_idx: &[usize],
    catalog: &StarCatalog,
    epoch: Option<f64>,
) -> (f64, f64) {
    let n = star_idx.len();
    if n == 0 {
        return (f64::INFINITY, f64::INFINITY);
    }
    let crop = central_crop(&panel.camera);
    let x0 = crop.x as f64;
    let x1 = (crop.x + crop.width) as f64;
    let y0 = crop.y as f64;
    let y1 = (crop.y + crop.height) as f64;
    let f = panel.camera.focal_px;
    let mut all_res = Vec::with_capacity(n);
    let mut all_sq = 0.0_f64;
    let mut crop_sq = 0.0_f64;
    let mut crop_count = 0usize;
    for (&si, &ci) in star_idx.iter().zip(cat_idx.iter()) {
        let ray = rot * Vector3::from(panel.vectors[si]);
        let sky = Vector3::from(catalog.vector(ci, epoch));
        let err = angular_dist(ray, sky) * f;
        let err_sq = err * err;
        all_res.push(err);
        all_sq += err_sq;
        let x = panel.xs[si];
        let y = panel.ys[si];
        if x >= x0 && x < x1 && y >= y0 && y < y1 {
            crop_sq += err_sq;
            crop_count += 1;
        }
    }
    let fit_px = if crop_count >= MIN_CROP_STARS {
        (crop_sq / crop_count as f64).sqrt()
    } else {
        (all_sq / n as f64).sqrt()
    };
    all_res.sort_by(f64::total_cmp);
    let p95_idx = ((0.95 * n as f64).ceil() as usize)
        .saturating_sub(1)
        .min(n - 1);
    (fit_px, all_res[p95_idx])
}

#[allow(clippy::too_many_arguments)]
fn build_solution(
    rot: &Matrix3<f64>,
    cam: &SolveCamera,
    matched: usize,
    log_odds: f64,
    fit_px: f64,
    residual_p95_px: f64,
    catalog_version: &str,
    hinted: bool,
    state: &SolveState,
) -> PlateSolution {
    let z = rot * Vector3::new(0.0, 0.0, 1.0);
    // Centre of the image, which differs from the optical axis when the principal point is shifted.
    let (icx, icy) = cam.image_center();
    let center = rot * Vector3::from(cam.ray(icx, icy));
    let (center_ra_deg, center_dec_deg) = vector_to_radec([center.x, center.y, center.z]);
    let up = rot * Vector3::new(0.0, -1.0, 0.0);
    let (n, e) = north_east(center_ra_deg, center_dec_deg, z);
    let raw_roll = up.dot(&e).atan2(up.dot(&n)).to_degrees();
    let roll_deg = if raw_roll <= -180.0 {
        raw_roll + 360.0
    } else {
        raw_roll
    };
    let fov_deg = (
        (2.0 * (cam.width as f64 * 0.5 / cam.focal_px).atan()).to_degrees(),
        (2.0 * (cam.height as f64 * 0.5 / cam.focal_px).atan()).to_degrees(),
    );
    let rotation = [
        [rot[(0, 0)], rot[(0, 1)], rot[(0, 2)]],
        [rot[(1, 0)], rot[(1, 1)], rot[(1, 2)]],
        [rot[(2, 0)], rot[(2, 1)], rot[(2, 2)]],
    ];
    PlateSolution {
        rotation,
        focal_px: cam.focal_px,
        k1: cam.k1,
        pp_shift_px: cam.pp_shift,
        center_ra_deg,
        center_dec_deg,
        roll_deg,
        fov_deg,
        matched,
        log_odds,
        fit_px,
        residual_p95_px,
        catalog_version: catalog_version.to_string(),
        hinted,
        tried: state.tried,
        elapsed_ms: state.started.elapsed().as_millis() as u64,
    }
}

enum PassOutcome {
    Solved(Box<PlateSolution>),
    NotFound,
    Timeout,
}

#[allow(clippy::too_many_arguments)]
fn blind_pass(
    f: f64,
    arc_tol: f64,
    xs: &[f64],
    ys: &[f64],
    radius_px: &[f64],
    input: &SolveInput,
    catalog: &StarCatalog,
    opts: &SolveOptions,
    state: &mut SolveState,
    check_min_zone: bool,
) -> Result<PassOutcome, SolveFailure> {
    let camera = SolveCamera {
        width: input.width,
        height: input.height,
        focal_px: f,
        k1: 0.0,
        pp_shift: (0.0, 0.0),
    };
    let zone = pattern_zone(xs, ys, &camera, input.mask);
    let zone_count = zone.iter().filter(|&&ok| ok).count();
    if zone_count < MIN_MATCHES {
        return if check_min_zone {
            Err(state.failure(REASON_TOO_FEW))
        } else {
            Ok(PassOutcome::NotFound)
        };
    }
    let panel = Panel::build(camera, xs, ys, radius_px, &zone);
    let zone_vecs: Vec<Vector3<f64>> = panel
        .vectors
        .iter()
        .zip(zone.iter())
        .filter(|&(_, &ok)| ok)
        .map(|(&v, _)| Vector3::from(v))
        .collect();
    let Some(centre) = mean_unit(&zone_vecs) else {
        return Ok(PassOutcome::NotFound);
    };
    let zone_diameter = 2.0
        * zone_vecs
            .iter()
            .map(|&v| angular_dist(v, centre))
            .fold(0.0_f64, f64::max);
    let all_bands = quad_bands();
    let rank: Vec<usize> = (0..panel.vectors.len()).collect();
    let dedupe_thresh = 1.0 + 2.0 * DEDUPE_DEG.to_radians().cos();
    let mut tried_rotations: Vec<Matrix3<f64>> = Vec::new();
    let epoch = input.epoch;

    for band_idx in (0..all_bands.len()).rev() {
        let band = all_bands[band_idx];
        if !(band.low < 0.9 * zone_diameter && band.high > 0.1 * zone_diameter) {
            continue;
        }
        if catalog.quads[band_idx].stars.is_empty() {
            continue;
        }
        let pattern = local_maxima(&panel.vectors, &rank, band.radius());
        let quads = build_quads(&panel.vectors, &pattern, &band, Some(&zone), Some(QUADS_PER_BAND));
        if quads.stars.is_empty() {
            continue;
        }
        let code_tree = catalog.code_tree(band_idx);
        let cat_quads = &catalog.quads[band_idx];
        for q in 0..quads.stars.len() {
            let img_arc = quads.arcs[q];
            if !img_arc.is_finite() || img_arc <= 0.0 {
                continue;
            }
            let q_stars = quads.stars[q];
            for m in code_tree.within(&quads.codes[q], CODE_TOLERANCE) {
                if state.started.elapsed() >= opts.budget {
                    return Ok(PassOutcome::Timeout);
                }
                let cat_arc = cat_quads.arcs[m] as f64;
                let ratio = cat_arc / img_arc;
                if !ratio.is_finite() || ratio <= 0.0 || (ratio - 1.0).abs() > arc_tol {
                    continue;
                }
                let f_c = f / ratio;
                if !f_c.is_finite() || f_c <= 0.0 {
                    continue;
                }
                let cam_c = camera.with_focal(f_c);
                let rays4 = [
                    cam_c.ray(xs[q_stars[0] as usize], ys[q_stars[0] as usize]),
                    cam_c.ray(xs[q_stars[1] as usize], ys[q_stars[1] as usize]),
                    cam_c.ray(xs[q_stars[2] as usize], ys[q_stars[2] as usize]),
                    cam_c.ray(xs[q_stars[3] as usize], ys[q_stars[3] as usize]),
                ];
                let m_stars = cat_quads.stars[m];
                let cat4 = [
                    catalog.vector(m_stars[0] as usize, epoch),
                    catalog.vector(m_stars[1] as usize, epoch),
                    catalog.vector(m_stars[2] as usize, epoch),
                    catalog.vector(m_stars[3] as usize, epoch),
                ];
                let Some((rot, rms)) = fit_rotation(&rays4, &cat4) else {
                    continue;
                };
                if rms > QUAD_FIT_FRAC * cat_arc {
                    continue;
                }
                if tried_rotations
                    .iter()
                    .any(|s| (rot * s.transpose()).trace() > dedupe_thresh)
                {
                    continue;
                }
                tried_rotations.push(rot);
                state.tried += 1;

                let panel_c = Panel::build(cam_c, xs, ys, radius_px, &zone);
                let sc = score(&panel_c, &rot, 1.0, 4, catalog, epoch);
                state.record(sc.matches, sc.odds);
                if sc.matches >= MIN_MATCHES && sc.odds >= ACCEPT_LOG_ODDS {
                    let best = refine_with_lens(
                        &panel_c, &rot, 4, xs, ys, radius_px, &zone, catalog, epoch,
                    );
                    if accept(best.score.matches, best.score.odds, best.fit_px) {
                        return Ok(PassOutcome::Solved(Box::new(build_solution(
                            &best.rot,
                            &best.camera,
                            best.score.matches,
                            best.score.odds,
                            best.fit_px,
                            best.p95_px,
                            &catalog.version,
                            false,
                            state,
                        ))));
                    }
                }
            }
        }
    }
    Ok(PassOutcome::NotFound)
}

/// Solve the camera-to-ICRS rotation (and focal length) of a star list against `catalog`.
pub fn solve(
    input: &SolveInput,
    catalog: &StarCatalog,
    opts: &SolveOptions,
) -> Result<PlateSolution, SolveFailure> {
    let mut state = SolveState {
        tried: 0,
        best_matches: 0,
        best_log_odds: 0.0,
        started: Instant::now(),
    };
    let diag = (input.width as f64).hypot(input.height as f64);
    let f0 = match input.focal_px {
        Some(f) => f,
        None => match input.pitch_um {
            Some(pitch) => focal_px(24.0, pitch),
            None => 24.0 / FULL_FRAME_DIAG_MM * diag,
        },
    };
    if input.width == 0 || input.height == 0 || !f0.is_finite() || f0 <= 0.0 {
        return Err(state.failure(REASON_NOT_FOUND));
    }

    let mut stars = input.stars.to_vec();
    stars.sort_by(|a, b| b.flux.total_cmp(&a.flux));
    let xs: Vec<f64> = stars.iter().map(|s| s.x as f64).collect();
    let ys: Vec<f64> = stars.iter().map(|s| s.y as f64).collect();
    let cx = (input.width as f64 - 1.0) * 0.5;
    let cy = (input.height as f64 - 1.0) * 0.5;
    let radius_px: Vec<f64> = xs
        .iter()
        .zip(ys.iter())
        .map(|(&x, &y)| (x - cx).hypot(y - cy))
        .collect();

    if let Some(hint) = opts.hint {
        let (k1, pp_shift) = opts.hint_lens.unwrap_or((0.0, (0.0, 0.0)));
        let camera = SolveCamera {
            width: input.width,
            height: input.height,
            focal_px: f0,
            k1,
            pp_shift,
        };
        let zone = pattern_zone(&xs, &ys, &camera, input.mask);
        let panel = Panel::build(camera, &xs, &ys, &radius_px, &zone);
        state.tried = 1;
        let best = refine_with_lens(
            &panel, &hint, 0, &xs, &ys, &radius_px, &zone, catalog, input.epoch,
        );
        state.record(best.score.matches, best.score.odds);
        if accept(best.score.matches, best.score.odds, best.fit_px) {
            return Ok(build_solution(
                &best.rot,
                &best.camera,
                best.score.matches,
                best.score.odds,
                best.fit_px,
                best.p95_px,
                &catalog.version,
                true,
                &state,
            ));
        }
        return Err(state.failure(REASON_HINT_FAILED));
    }

    if input.focal_px.is_none() && opts.focal_sweep == FocalSweep::Off {
        return Err(state.failure(REASON_NO_FOCAL));
    }

    let mut checked_zone = false;
    let skip_zero = input.focal_px.is_some();
    if skip_zero {
        checked_zone = true;
        match blind_pass(
            f0,
            ARC_TOLERANCE,
            &xs,
            &ys,
            &radius_px,
            input,
            catalog,
            opts,
            &mut state,
            true,
        )? {
            PassOutcome::Solved(sol) => return Ok(*sol),
            PassOutcome::Timeout => return Err(state.failure(REASON_TIMEOUT)),
            PassOutcome::NotFound => {}
        }
    }

    if opts.focal_sweep == FocalSweep::Auto {
        let f_min = SWEEP_MIN_MM / FULL_FRAME_DIAG_MM * diag;
        let f_max = SWEEP_MAX_MM / FULL_FRAME_DIAG_MM * diag;
        let mut try_focal = |f: f64| -> Result<Option<PassOutcome>, SolveFailure> {
            if f < f_min || f > f_max {
                return Ok(None);
            }
            let first = !checked_zone;
            checked_zone = true;
            let outcome = blind_pass(
                f,
                SWEEP_ARC_TOLERANCE,
                &xs,
                &ys,
                &radius_px,
                input,
                catalog,
                opts,
                &mut state,
                first,
            )?;
            Ok(Some(outcome))
        };
        // k = 0 again even after the given-focal pass: the sweep's wider arc tolerance
        // covers focal errors between ARC_TOLERANCE and half a sweep step.
        {
            match try_focal(f0)? {
                Some(PassOutcome::Solved(sol)) => return Ok(*sol),
                Some(PassOutcome::Timeout) => return Err(state.failure(REASON_TIMEOUT)),
                _ => {}
            }
        }
        let mut pos_done = false;
        let mut neg_done = false;
        let mut step = 1_i32;
        while !(pos_done && neg_done) {
            if !pos_done {
                let f_pos = f0 * SWEEP_STEP.powi(step);
                if f_pos > f_max {
                    pos_done = true;
                } else {
                    match try_focal(f_pos)? {
                        Some(PassOutcome::Solved(sol)) => return Ok(*sol),
                        Some(PassOutcome::Timeout) => return Err(state.failure(REASON_TIMEOUT)),
                        _ => {}
                    }
                }
            }
            if !neg_done {
                let f_neg = f0 * SWEEP_STEP.powi(-step);
                if f_neg < f_min {
                    neg_done = true;
                } else {
                    match try_focal(f_neg)? {
                        Some(PassOutcome::Solved(sol)) => return Ok(*sol),
                        Some(PassOutcome::Timeout) => return Err(state.failure(REASON_TIMEOUT)),
                        _ => {}
                    }
                }
            }
            step += 1;
        }
    }

    Err(state.failure(REASON_NOT_FOUND))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
        a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
    }

    #[test]
    fn accept_log_odds_is_ln_1e9() {
        assert_eq!(ACCEPT_LOG_ODDS, 1e9_f64.ln());
    }

    #[test]
    fn ray_project_round_trip() {
        for k1 in [0.0, -0.02] {
            let cam = SolveCamera {
                width: 6000,
                height: 4000,
                focal_px: 4040.0,
                k1,
                pp_shift: (0.0, 0.0),
            };
            let (cx, cy) = cam.principal_point();
            let center_ray = cam.ray(cx, cy);
            assert!((center_ray[0]).abs() < 1e-15);
            assert!((center_ray[1]).abs() < 1e-15);
            assert!((center_ray[2] - 1.0).abs() < 1e-15);

            let corners = [
                (0.0, 0.0),
                (5999.0, 0.0),
                (0.0, 3999.0),
                (5999.0, 3999.0),
            ];
            let mut pts: Vec<(f64, f64)> = corners.to_vec();
            for iy in 0..14 {
                for ix in 0..14 {
                    let x = ix as f64 / 13.0 * 5999.0;
                    let y = iy as f64 / 13.0 * 3999.0;
                    pts.push((x, y));
                }
            }
            for (x, y) in pts {
                let r = cam.ray(x, y);
                let (px, py) = cam.project(r).unwrap();
                assert!((px - x).abs() < 1e-6, "k1={k1} x={x} got {px}");
                assert!((py - y).abs() < 1e-6, "k1={k1} y={y} got {py}");
            }
        }
    }

    #[test]
    fn fit_rotation_recovers_rotation() {
        let truth = rotation_looking_at(83.8, -5.4, 30.0);
        let mut seed = 12345_u64;
        let mut next = || {
            seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = seed;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            ((z ^ (z >> 31)) >> 11) as f64 / ((1_u64 << 53) as f64)
        };
        let mut image = Vec::with_capacity(50);
        let mut sky = Vec::with_capacity(50);
        for _ in 0..50 {
            let z = 2.0 * next() - 1.0;
            let phi = 2.0 * std::f64::consts::PI * next();
            let r = (1.0 - z * z).max(0.0).sqrt();
            let im = [r * phi.cos(), r * phi.sin(), z];
            let sk = truth * Vector3::from(im);
            image.push(im);
            sky.push([sk[0], sk[1], sk[2]]);
        }
        let (est, rms) = fit_rotation(&image, &sky).unwrap();
        assert!(rotation_angle_deg(&truth, &est) < 1e-9);
        assert!(rms < 1e-12);

        let mirrored: Vec<[f64; 3]> = image.iter().map(|v| [-v[0], v[1], v[2]]).collect();
        let (est_m, _) = fit_rotation(&mirrored, &sky).unwrap();
        assert!((est_m.determinant() - 1.0).abs() < 1e-12);
    }

    #[test]
    fn fit_rotation_needs_three_pairs() {
        let a = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let b = [[0.0, 1.0, 0.0], [1.0, 0.0, 0.0]];
        assert!(fit_rotation(&a, &b).is_none());
    }

    #[test]
    fn poisson_log_sf_matches_reference() {
        let path = format!("{}/tests/data/quad_fixture.json", env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(path).unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        let entries = v["poisson_logsf"].as_array().unwrap();
        assert!(!entries.is_empty());
        for e in entries {
            let k = e["k"].as_i64().unwrap();
            let lambda = e["lambda"].as_f64().unwrap();
            let expected = e["logsf"].as_f64().unwrap();
            let actual = poisson_log_sf(k - 1, lambda);
            let rel = (actual - expected).abs() / expected.abs().max(1e-15);
            assert!(rel < 1e-9, "k={k} lambda={lambda}: got {actual}, want {expected}");
        }
    }

    #[test]
    fn poisson_log_sf_large_k_is_finite() {
        let val = poisson_log_sf(999, 3.0);
        assert!(val.is_finite());
        assert!(val < -1000.0);
    }

    #[test]
    fn rotation_looking_at_points_axis_and_up() {
        let ra = 83.8;
        let dec = -5.4;
        let c = radec_to_vector(ra, dec);
        let (sr, cr) = ra.to_radians().sin_cos();
        let (sd, cd) = dec.to_radians().sin_cos();
        let n = [-sd * cr, -sd * sr, cd];
        let e = [-sr, cr, 0.0];

        let r0 = rotation_looking_at(ra, dec, 0.0);
        let z0 = r0 * Vector3::new(0.0, 0.0, 1.0);
        let up0 = r0 * Vector3::new(0.0, -1.0, 0.0);
        assert!((dot3([z0[0], z0[1], z0[2]], c) - 1.0).abs() < 1e-12);
        assert!((dot3([up0[0], up0[1], up0[2]], n) - 1.0).abs() < 1e-12);
        assert!((r0.determinant() - 1.0).abs() < 1e-12);

        let r90 = rotation_looking_at(ra, dec, 90.0);
        let z90 = r90 * Vector3::new(0.0, 0.0, 1.0);
        let up90 = r90 * Vector3::new(0.0, -1.0, 0.0);
        assert!((dot3([z90[0], z90[1], z90[2]], c) - 1.0).abs() < 1e-12);
        assert!((dot3([up90[0], up90[1], up90[2]], e) - 1.0).abs() < 1e-12);
        assert!((r90.determinant() - 1.0).abs() < 1e-12);
    }

    #[test]
    fn central_crop_matches_python_formula() {
        let cam = SolveCamera {
            width: 6000,
            height: 4000,
            focal_px: 4040.0,
            k1: 0.0,
            pp_shift: (0.0, 0.0),
        };
        assert_eq!(
            central_crop(&cam),
            Region {
                x: 2287,
                y: 1524,
                width: 1425,
                height: 950,
            }
        );

        let long_cam = SolveCamera {
            width: 6000,
            height: 4000,
            focal_px: 30_000.0,
            k1: 0.0,
            pp_shift: (0.0, 0.0),
        };
        assert_eq!(
            central_crop(&long_cam),
            Region {
                x: 0,
                y: 0,
                width: 6000,
                height: 4000,
            }
        );
    }

    #[test]
    fn ground_boundary_excludes_pattern_stars() {
        let cam = SolveCamera {
            width: 6000,
            height: 4000,
            focal_px: 4040.0,
            k1: 0.0,
            pp_shift: (0.0, 0.0),
        };
        let mut alpha = vec![1.0_f32; 6000 * 4000];
        for y in 2400..4000 {
            for x in 0..6000 {
                alpha[y * 6000 + x] = 0.0;
            }
        }
        let mask = SkyMask {
            width: 6000,
            height: 4000,
            alpha,
        };
        let mut xs = Vec::new();
        let mut ys = Vec::new();
        let mut y = 0;
        while y < 4000 {
            let mut x = 0;
            while x < 6000 {
                xs.push(x as f64);
                ys.push(y as f64);
                x += 100;
            }
            y += 100;
        }
        let min_clear = HORIZON_DEG.to_radians() * cam.focal_px - MASK_CELL_PX as f64;
        let zone = pattern_zone(&xs, &ys, &cam, Some(&mask));
        let mut saw_near_ok = false;
        for (i, &ok) in zone.iter().enumerate() {
            let dist_to_edge = 2400.0 - ys[i];
            if ok {
                assert!(
                    dist_to_edge >= min_clear,
                    "star ({}, {}) dist={dist_to_edge} < {min_clear}",
                    xs[i],
                    ys[i]
                );
                if dist_to_edge < min_clear + 150.0 {
                    saw_near_ok = true;
                }
            }
        }
        assert!(saw_near_ok);

        let no_mask = pattern_zone(&xs, &ys, &cam, None);
        let (cx, cy) = cam.principal_point();
        let max_r = ZONE * (6000.0_f64).hypot(4000.0) * 0.5;
        for (i, &ok) in no_mask.iter().enumerate() {
            assert_eq!(ok, (xs[i] - cx).hypot(ys[i] - cy) <= max_r);
        }
    }

    #[test]
    fn detect_for_solve_sorts_by_flux() {
        let w = 400_u32;
        let h = 300_u32;
        let mut img = LinearImage::new_zeroed(w, h);
        let mut seed = 9999_u64;
        let mut next = || {
            seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = seed;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            ((z ^ (z >> 31)) >> 11) as f64 / ((1_u64 << 53) as f64)
        };
        for i in 0..50 {
            let cx = 20.0 + next() * (w as f64 - 40.0);
            let cy = 20.0 + next() * (h as f64 - 40.0);
            let amp = 0.08 + (i as f64 / 49.0) * 0.7;
            let sigma2 = 2.0 * 1.4_f64 * 1.4_f64;
            let y0 = (cy - 5.0).max(0.0) as u32;
            let y1 = (cy + 5.0).min((h - 1) as f64) as u32;
            let x0 = (cx - 5.0).max(0.0) as u32;
            let x1 = (cx + 5.0).min((w - 1) as f64) as u32;
            for py in y0..=y1 {
                for px in x0..=x1 {
                    let dx = px as f64 - cx;
                    let dy = py as f64 - cy;
                    let val = (amp * (-(dx * dx + dy * dy) / sigma2).exp()) as f32;
                    let cur = img.get_rgb_f32(px, py);
                    img.set_rgb_f32(px, py, [cur[0] + val, cur[1] + val, cur[2] + val]);
                }
            }
        }
        let stars = detect_for_solve(&img, None);
        assert!(!stars.is_empty());
        assert!(stars.len() <= SOLVE_MAX_STARS);
        for pair in stars.windows(2) {
            assert!(pair[0].flux >= pair[1].flux);
        }
    }

    #[test]
    fn rotation_looking_at_is_proper_at_and_near_the_pole() {
        for dec in [89.9, 89.999, 89.9995, 90.0, -90.0] {
            let r = rotation_looking_at(30.0, dec, 15.0);
            assert!((r.determinant() - 1.0).abs() < 1e-9, "dec {dec}");
            assert!((r.transpose() * r - Matrix3::identity()).norm() < 1e-9, "dec {dec}");
        }
    }

    fn angle_diff_deg(a: f64, b: f64) -> f64 {
        (a - b + 180.0).rem_euclid(360.0) - 180.0
    }

    fn rz(deg: f64) -> Matrix3<f64> {
        let (s, c) = deg.to_radians().sin_cos();
        Matrix3::new(c, -s, 0.0, s, c, 0.0, 0.0, 0.0, 1.0)
    }

    fn common_cam(focal_mm: f64) -> SolveCamera {
        SolveCamera {
            width: 6000,
            height: 4000,
            focal_px: focal_px(focal_mm, 5.94),
            k1: 0.0,
            pp_shift: (0.0, 0.0),
        }
    }

    #[test]
    fn solves_synthetic_24mm_field() {
        let cat = synthetic::synthetic_catalog();
        let cam = common_cam(24.0);
        let truth = rotation_looking_at(280.0, 35.0, 20.0);
        let stars = synthetic::project_field(cat, &cam, &truth, &synthetic::FieldOptions::default());
        let input = SolveInput {
            stars: &stars,
            width: cam.width,
            height: cam.height,
            mask: None,
            focal_px: Some(cam.focal_px),
            pitch_um: Some(5.94),
            epoch: None,
        };
        let opts = SolveOptions {
            focal_sweep: FocalSweep::Off,
            ..SolveOptions::default()
        };
        let sol = solve(&input, cat, &opts).unwrap();
        assert!(rotation_angle_deg(&truth, &sol.rotation_matrix()) < 0.05);
        assert!(sol.matched >= 30);
        assert!(sol.log_odds >= ACCEPT_LOG_ODDS);
        assert!(sol.fit_px < 1.0);
        assert!(angle_diff_deg(sol.center_ra_deg, 280.0).abs() < 0.05);
        assert!((sol.center_dec_deg - 35.0).abs() < 0.05);
        assert!(angle_diff_deg(sol.roll_deg, 20.0).abs() < 0.05);
    }

    #[test]
    fn solves_synthetic_50mm_field() {
        let cat = synthetic::synthetic_catalog();
        let cam = common_cam(50.0);
        let truth = rotation_looking_at(60.0, -20.0, -45.0);
        let stars = synthetic::project_field(cat, &cam, &truth, &synthetic::FieldOptions::default());
        let input = SolveInput {
            stars: &stars,
            width: cam.width,
            height: cam.height,
            mask: None,
            focal_px: Some(cam.focal_px),
            pitch_um: Some(5.94),
            epoch: None,
        };
        let opts = SolveOptions {
            focal_sweep: FocalSweep::Off,
            ..SolveOptions::default()
        };
        let sol = solve(&input, cat, &opts).unwrap();
        assert!(rotation_angle_deg(&truth, &sol.rotation_matrix()) < 0.05);
        assert!(sol.matched >= 30);
        assert!(sol.log_odds >= ACCEPT_LOG_ODDS);
        assert!(sol.fit_px < 1.0);
        assert!(angle_diff_deg(sol.center_ra_deg, 60.0).abs() < 0.05);
        assert!((sol.center_dec_deg + 20.0).abs() < 0.05);
        assert!(angle_diff_deg(sol.roll_deg, -45.0).abs() < 0.05);
    }

    #[test]
    fn mirrored_field_is_not_solved() {
        let cat = synthetic::synthetic_catalog();
        let cam = common_cam(24.0);
        let truth = rotation_looking_at(280.0, 35.0, 20.0);
        let field_opts = synthetic::FieldOptions {
            mirror_x: true,
            ..synthetic::FieldOptions::default()
        };
        let stars = synthetic::project_field(cat, &cam, &truth, &field_opts);
        let input = SolveInput {
            stars: &stars,
            width: cam.width,
            height: cam.height,
            mask: None,
            focal_px: Some(cam.focal_px),
            pitch_um: Some(5.94),
            epoch: None,
        };
        let opts = SolveOptions {
            focal_sweep: FocalSweep::Auto,
            ..SolveOptions::default()
        };
        assert!(solve(&input, cat, &opts).is_err());
    }

    #[test]
    fn solves_with_4pct_focal_error() {
        let cat = synthetic::synthetic_catalog();
        let cam = common_cam(24.0);
        let truth = rotation_looking_at(280.0, 35.0, 20.0);
        let stars = synthetic::project_field(cat, &cam, &truth, &synthetic::FieldOptions::default());
        let input = SolveInput {
            stars: &stars,
            width: cam.width,
            height: cam.height,
            mask: None,
            focal_px: Some(cam.focal_px * 1.04),
            pitch_um: Some(5.94),
            epoch: None,
        };
        let opts = SolveOptions {
            focal_sweep: FocalSweep::Off,
            ..SolveOptions::default()
        };
        let sol = solve(&input, cat, &opts).unwrap();
        assert!((sol.focal_px - cam.focal_px).abs() / cam.focal_px < 0.01);
    }

    fn focal_error_input<'a>(stars: &'a [Star], cam: &SolveCamera, factor: f64) -> SolveInput<'a> {
        SolveInput {
            stars,
            width: cam.width,
            height: cam.height,
            mask: None,
            focal_px: Some(cam.focal_px * factor),
            pitch_um: Some(5.94),
            epoch: None,
        }
    }

    #[test]
    fn solves_with_6pct_focal_error_via_sweep() {
        let cat = synthetic::synthetic_catalog();
        let cam = common_cam(24.0);
        let truth = rotation_looking_at(280.0, 35.0, 20.0);
        let stars = synthetic::project_field(cat, &cam, &truth, &synthetic::FieldOptions::default());
        let auto = SolveOptions { focal_sweep: FocalSweep::Auto, ..SolveOptions::default() };
        let sol = solve(&focal_error_input(&stars, &cam, 1.06), cat, &auto).unwrap();
        assert!((sol.focal_px - cam.focal_px).abs() / cam.focal_px < 0.01);
        assert!(rotation_angle_deg(&truth, &sol.rotation_matrix()) < 0.05);
    }

    #[test]
    fn large_focal_error_needs_the_sweep() {
        // 20 % is far outside ARC_TOLERANCE: only the sweep's other focal steps can find it.
        let cat = synthetic::synthetic_catalog();
        let cam = common_cam(24.0);
        let truth = rotation_looking_at(280.0, 35.0, 20.0);
        let stars = synthetic::project_field(cat, &cam, &truth, &synthetic::FieldOptions::default());
        let input = focal_error_input(&stars, &cam, 1.20);
        let off = SolveOptions { focal_sweep: FocalSweep::Off, ..SolveOptions::default() };
        assert!(solve(&input, cat, &off).is_err());
        let auto = SolveOptions { focal_sweep: FocalSweep::Auto, ..SolveOptions::default() };
        let sol = solve(&input, cat, &auto).unwrap();
        assert!((sol.focal_px - cam.focal_px).abs() / cam.focal_px < 0.01);
    }

    #[test]
    fn recovers_radial_distortion() {
        let cat = synthetic::synthetic_catalog();
        let cam = SolveCamera { k1: -0.05, ..common_cam(24.0) };
        let truth = rotation_looking_at(280.0, 35.0, 20.0);
        let stars = synthetic::project_field(cat, &cam, &truth, &synthetic::FieldOptions::default());
        let input = SolveInput {
            stars: &stars,
            width: cam.width,
            height: cam.height,
            mask: None,
            focal_px: Some(cam.focal_px),
            pitch_um: Some(5.94),
            epoch: None,
        };
        let sol = solve(&input, cat, &SolveOptions::default()).unwrap();
        assert!((sol.k1 - cam.k1).abs() < 0.005, "k1 {}", sol.k1);
        assert!((sol.focal_px - cam.focal_px).abs() / cam.focal_px < 0.005);
        assert!(sol.fit_px < 1.0, "fit {}", sol.fit_px);
        assert!(sol.residual_p95_px < 1.5, "p95 {}", sol.residual_p95_px);
        assert!(rotation_angle_deg(&truth, &sol.rotation_matrix()) < 0.05);
    }

    #[test]
    fn recovers_principal_point_shift() {
        let cat = synthetic::synthetic_catalog();
        let cam = SolveCamera {
            k1: -0.05,
            pp_shift: (20.0, -15.0),
            ..common_cam(24.0)
        };
        let truth = rotation_looking_at(280.0, 35.0, 20.0);
        let stars = synthetic::project_field(cat, &cam, &truth, &synthetic::FieldOptions::default());
        let input = SolveInput {
            stars: &stars,
            width: cam.width,
            height: cam.height,
            mask: None,
            focal_px: Some(cam.focal_px),
            pitch_um: Some(5.94),
            epoch: None,
        };
        let sol = solve(&input, cat, &SolveOptions::default()).unwrap();
        let (sx, sy) = sol.pp_shift_px;
        assert!((sx - 20.0).abs() < 1.5 && (sy + 15.0).abs() < 1.5, "shift ({sx}, {sy})");
        assert!((sol.k1 - cam.k1).abs() < 0.005, "k1 {}", sol.k1);
        assert!(sol.residual_p95_px < 1.5, "p95 {}", sol.residual_p95_px);
        assert!(rotation_angle_deg(&truth, &sol.rotation_matrix()) < 0.05);
    }

    #[test]
    fn solves_without_focal_length() {
        let cat = synthetic::synthetic_catalog();
        let cam = SolveCamera {
            width: 5472,
            height: 3648,
            focal_px: focal_px(35.0, 6.55),
            k1: 0.0,
            pp_shift: (0.0, 0.0),
        };
        let truth = rotation_looking_at(280.0, 35.0, 20.0);
        let stars = synthetic::project_field(cat, &cam, &truth, &synthetic::FieldOptions::default());
        let input = SolveInput {
            stars: &stars,
            width: cam.width,
            height: cam.height,
            mask: None,
            focal_px: None,
            pitch_um: Some(6.55),
            epoch: None,
        };
        let opts = SolveOptions {
            focal_sweep: FocalSweep::Auto,
            ..SolveOptions::default()
        };
        let sol = solve(&input, cat, &opts).unwrap();
        assert!((sol.focal_px - cam.focal_px).abs() / cam.focal_px < 0.01);
    }

    #[test]
    fn hinted_solve_skips_patterns() {
        let cat = synthetic::synthetic_catalog();
        let cam = common_cam(24.0);
        let truth = rotation_looking_at(280.0, 35.0, 20.0);
        let stars = synthetic::project_field(cat, &cam, &truth, &synthetic::FieldOptions::default());
        let input = SolveInput {
            stars: &stars,
            width: cam.width,
            height: cam.height,
            mask: None,
            focal_px: Some(cam.focal_px),
            pitch_um: Some(5.94),
            epoch: None,
        };
        let blind = solve(
            &input,
            cat,
            &SolveOptions {
                focal_sweep: FocalSweep::Off,
                ..SolveOptions::default()
            },
        )
        .unwrap();
        let hint = truth * rz(0.1);
        let hinted = solve(
            &input,
            cat,
            &SolveOptions {
                focal_sweep: FocalSweep::Off,
                hint: Some(hint),
                ..SolveOptions::default()
            },
        )
        .unwrap();
        assert!(hinted.hinted);
        assert_eq!(hinted.tried, 1);
        // Compare the fastest of several runs: single millisecond timings flake under load.
        let fastest = |opts: &SolveOptions| {
            (0..5)
                .map(|_| {
                    let t = std::time::Instant::now();
                    solve(&input, cat, opts).unwrap();
                    t.elapsed()
                })
                .min()
                .unwrap()
        };
        let blind_opts = SolveOptions { focal_sweep: FocalSweep::Off, ..SolveOptions::default() };
        let hint_opts = SolveOptions { hint: Some(hint), ..blind_opts.clone() };
        assert!(fastest(&hint_opts) < fastest(&blind_opts));
        assert!(blind.tried >= 1);
    }

    #[test]
    fn hint_far_off_does_not_verify() {
        let cat = synthetic::synthetic_catalog();
        let cam = common_cam(24.0);
        let truth = rotation_looking_at(280.0, 35.0, 20.0);
        let stars = synthetic::project_field(cat, &cam, &truth, &synthetic::FieldOptions::default());
        let input = SolveInput {
            stars: &stars,
            width: cam.width,
            height: cam.height,
            mask: None,
            focal_px: Some(cam.focal_px),
            pitch_um: Some(5.94),
            epoch: None,
        };
        let err = solve(
            &input,
            cat,
            &SolveOptions {
                focal_sweep: FocalSweep::Off,
                hint: Some(truth * rz(10.0)),
                ..SolveOptions::default()
            },
        )
        .unwrap_err();
        assert_eq!(err.reason, "hint did not verify");
    }

    #[test]
    fn too_few_stars_is_a_clean_failure() {
        let cat = synthetic::synthetic_catalog();
        let cam = common_cam(24.0);
        let truth = rotation_looking_at(280.0, 35.0, 20.0);
        let mut stars =
            synthetic::project_field(cat, &cam, &truth, &synthetic::FieldOptions::default());
        stars.truncate(5);
        let input = SolveInput {
            stars: &stars,
            width: cam.width,
            height: cam.height,
            mask: None,
            focal_px: Some(cam.focal_px),
            pitch_um: Some(5.94),
            epoch: None,
        };
        let err = solve(&input, cat, &SolveOptions::default()).unwrap_err();
        assert!(
            err.reason.contains("Too few stars"),
            "unexpected reason: {}",
            err.reason
        );
    }

    #[test]
    fn random_fields_are_never_accepted_synthetic() {
        use rayon::prelude::*;

        let cat = synthetic::synthetic_catalog();
        let f = focal_px(24.0, 5.94);
        let opts = SolveOptions {
            budget: Duration::from_secs(3),
            focal_sweep: FocalSweep::Off,
            hint: None,
            hint_lens: None,
        };
        let accepted: usize = (0..200_u64)
            .into_par_iter()
            .filter(|&seed| {
                let stars = synthetic::random_field(6000, 4000, 300, seed);
                let input = SolveInput {
                    stars: &stars,
                    width: 6000,
                    height: 4000,
                    mask: None,
                    focal_px: Some(f),
                    pitch_um: Some(5.94),
                    epoch: None,
                };
                solve(&input, cat, &opts).is_ok()
            })
            .count();
        assert_eq!(accepted, 0);
    }

    /// Every saved pixel leads to the same sky position through the WCS cards as through the
    /// camera model, for all rotations and flips, also next to the pole.
    #[test]
    fn wcs_cards_match_the_camera_in_every_orientation_and_crop() {
        use crate::crop::PxRect;
        use crate::transform::Orientation;
        for (ra, dec) in [(280.0, 40.0), (10.0, -75.0), (30.0, 89.9995)] {
            let rot = rotation_looking_at(ra, dec, 25.0);
            let camera = SolveCamera { width: 120, height: 80, focal_px: 100.0, k1: 0.0, pp_shift: (3.5, -2.25) };
            let sol = PlateSolution {
                rotation: std::array::from_fn(|r| std::array::from_fn(|c| rot[(r, c)])),
                focal_px: camera.focal_px,
                k1: 0.0,
                pp_shift_px: camera.pp_shift,
                center_ra_deg: ra,
                center_dec_deg: dec,
                roll_deg: 25.0,
                fov_deg: (60.0, 40.0),
                matched: 0,
                log_odds: 0.0,
                fit_px: 0.0,
                residual_p95_px: 0.0,
                catalog_version: String::new(),
                hinted: false,
                tried: 0,
                elapsed_ms: 0,
            };
            for turns in 0..4 {
                for (flip_h, flip_v) in [(false, false), (true, false), (false, true), (true, true)] {
                    let o = Orientation { rotation_quarter_turns: turns, flip_h, flip_v };
                  for crop in [None, Some(PxRect { x: 10, y: 6, w: 50, h: 40 })] {
                    let cards = wcs_cards(&sol, 120, 80, o, crop);
                    let get = |k: &str| match cards.iter().find(|(n, _)| n == k).unwrap().1 {
                        crate::fits::FitsValue::Float(v) => v,
                        _ => panic!("{k} is not a number"),
                    };
                    let whole = o.output_dimensions(120, 80);
                    let PxRect { x: left, y: top, w, h } =
                        crop.unwrap_or(PxRect { x: 0, y: 0, w: whole.0, h: whole.1 });
                    for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1), (w / 2, h / 3)] {
                        let (sx, sy) = o.dst_to_src_px(x + left, y + top, 120, 80);
                        let want = rot * Vector3::from(camera.ray(sx as f64, sy as f64));
                        // Inverse gnomonic projection from FITS pixel coordinates.
                        let dx = x as f64 + 1.0 - get("CRPIX1");
                        let dy = (h - y) as f64 - get("CRPIX2");
                        let xi = (get("CD1_1") * dx + get("CD1_2") * dy).to_radians();
                        let eta = (get("CD2_1") * dx + get("CD2_2") * dy).to_radians();
                        let (a0, d0) = (get("CRVAL1").to_radians(), get("CRVAL2").to_radians());
                        let den = d0.cos() - eta * d0.sin();
                        let a = a0 + xi.atan2(den);
                        let d = (d0.sin() + eta * d0.cos()).atan2(xi.hypot(den));
                        let got = Vector3::from(radec_to_vector(a.to_degrees(), d.to_degrees()));
                        let err_px = (got - want).norm() * camera.focal_px;
                        assert!(err_px < 1e-3, "dec {dec} {o:?} {crop:?} ({x}, {y}): {err_px} px");
                    }
                  }
                }
            }
        }
    }
}
