//! Blind and hinted plate solving by four-star patterns against the bundled star catalog.
//!
//! Method from astrometry.net (Lang et al. 2010) and tetra3 (Apache-2.0), via AstroMosaic R8;
//! implemented fresh.

pub mod synthetic;

use nalgebra::{Matrix3, Vector3};
use serde::Serialize;

use crate::image_buf::{LinearImage, SkyMask};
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

/// Pinhole camera with radial distortion (`x` right, `y` down, `z` forward; right-handed).
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct SolveCamera {
    pub width: u32,
    pub height: u32,
    pub focal_px: f64,
    pub k1: f64,
}

impl SolveCamera {
    pub fn principal_point(&self) -> (f64, f64) {
        ((self.width as f64 - 1.0) * 0.5, (self.height as f64 - 1.0) * 0.5)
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
    stars
}

/// For each star `(x, y)`, whether it lies inside the radial zone and far enough from ground mask cells.
#[cfg_attr(not(test), allow(dead_code))] // used by solve() in part B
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
    let (cx, cy) = camera.principal_point();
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
    let (px, py) = camera.principal_point();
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

/// Camera-to-sky rotation whose optical axis (`+z`) points at `(ra_deg, dec_deg)` and whose
/// image "up" (`-y`) is rotated `roll_deg` from celestial north toward east.
/// At the poles (`|dec| >= 89.999°`), north is `+y` projected onto the tangent plane and east is `n × c`.
pub fn rotation_looking_at(ra_deg: f64, dec_deg: f64, roll_deg: f64) -> Matrix3<f64> {
    let c = Vector3::from(radec_to_vector(ra_deg, dec_deg));
    let (n, e) = if dec_deg.abs() >= 89.999 {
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
    };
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

}
