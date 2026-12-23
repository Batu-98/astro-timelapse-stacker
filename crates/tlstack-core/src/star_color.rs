//! Photometric star colour: catalog colours of the stars in a plate-solved frame.
//!
//! A star's Gaia `BP-RP` gives its effective temperature, and a black body of that temperature
//! gives the colour the star should have in linear sRGB. A solar-type (G2V) star is white. The
//! astro stage compares these colours with the measured ones to find the colour cast.
//!
//! Sources:
//! - `BP-RP` to temperature: E. Mamajek, "A Modern Mean Dwarf Stellar Color and Effective
//!   Temperature Sequence", version 2022.04.16 (Gaia DR2 colours); cite Pecaut & Mamajek 2013,
//!   ApJS 208, 9.
//! - CIE 1931 colour matching functions: the multi-lobe fit of Wyman, Sloan & Shirley 2013,
//!   JCGT 2(2).

use nalgebra::Vector3;

use crate::calibration::fast_median;
use crate::catalog::StarCatalog;
use crate::platesolve::{PlateSolution, SolveCamera};

/// `(BP-RP, effective temperature in K)` of main-sequence stars, A0V to M3V. The source has no
/// `BP-RP` for B stars, so nothing hotter is used.
const COLOR_TEMPERATURE: [(f64, f64); 20] = [
    (-0.037, 9700.0),
    (0.068, 8800.0),
    (0.194, 8100.0),
    (0.377, 7220.0),
    (0.490, 6820.0),
    (0.587, 6550.0),
    (0.694, 6180.0),
    (0.784, 5930.0),
    (0.823, 5770.0),
    (0.850, 5660.0),
    (0.900, 5480.0),
    (0.983, 5270.0),
    (1.10, 5100.0),
    (1.34, 4600.0),
    (1.43, 4440.0),
    (1.70, 4100.0),
    (1.84, 3850.0),
    (2.09, 3660.0),
    (2.23, 3560.0),
    (2.50, 3430.0),
];

/// Temperature of the white reference, a G2V star.
pub const WHITE_TEMPERATURE_K: f64 = 5770.0;
/// Catalog `BP-RP` step in magnitudes.
const BP_RP_STEP: f64 = 0.05;
/// Catalog marker for a star without a colour.
const BP_RP_MISSING: i8 = -128;
/// A neighbour whose centre is within this many pixels of the flux window adds light to it.
const BLEND_MARGIN_PX: f32 = 3.0;
/// A neighbour at most this many magnitudes fainter makes the measured colour unusable.
const BLEND_MAG: f32 = 2.5;
/// Two stars closer than this in expected colour say nothing about the slope.
const MIN_COLOR_SPREAD: f32 = 0.1;
/// Below this many star pairs the slope is taken as 1.
const MIN_SLOPE_PAIRS: usize = 10;
/// Smallest and largest distance between a measured star and its catalog position, in pixels.
const MATCH_MIN_PX: f32 = 1.5;
const MATCH_MAX_PX: f32 = 6.0;

/// Effective temperature for a `BP-RP` colour; `None` outside the range of the table.
pub fn temperature_from_bp_rp(bp_rp: f64) -> Option<f64> {
    let i = COLOR_TEMPERATURE
        .windows(2)
        .position(|w| bp_rp >= w[0].0 && bp_rp <= w[1].0)?;
    let ((c0, t0), (c1, t1)) = (COLOR_TEMPERATURE[i], COLOR_TEMPERATURE[i + 1]);
    Some(t0 + (t1 - t0) * (bp_rp - c0) / (c1 - c0))
}

/// CIE 1931 XYZ (arbitrary scale) of a black body.
fn black_body_xyz(temperature: f64) -> [f64; 3] {
    let lobe = |l: f64, a: f64, mu: f64, s1: f64, s2: f64| {
        let t = (l - mu) / if l < mu { s1 } else { s2 };
        a * (-0.5 * t * t).exp()
    };
    let mut xyz = [0.0; 3];
    for nm in (380..=780).step_by(5) {
        let l = nm as f64;
        let power = l.powi(-5) / ((1.438_776_877e7 / (l * temperature)).exp() - 1.0);
        xyz[0] += power
            * (lobe(l, 1.056, 599.8, 37.9, 31.0)
                + lobe(l, 0.362, 442.0, 16.0, 26.7)
                + lobe(l, -0.065, 501.1, 20.4, 26.2));
        xyz[1] += power * (lobe(l, 0.821, 568.8, 46.9, 40.5) + lobe(l, 0.286, 530.9, 16.3, 31.1));
        xyz[2] += power * (lobe(l, 1.217, 437.0, 11.8, 36.0) + lobe(l, 0.681, 459.0, 26.0, 13.8));
    }
    xyz
}

/// `[ln(R/G), ln(B/G)]` of a black body in linear sRGB, before the white reference is applied.
fn black_body_log_ratios(temperature: f64) -> [f64; 2] {
    let [x, y, z] = black_body_xyz(temperature);
    let r = 3.2406 * x - 1.5372 * y - 0.4986 * z;
    let g = -0.9689 * x + 1.8758 * y + 0.0415 * z;
    let b = 0.0557 * x - 0.2040 * y + 1.0570 * z;
    [(r / g).ln(), (b / g).ln()]
}

/// Expected `[ln(R/G), ln(B/G)]` in linear sRGB for a star of this `BP-RP`, with a G2V star at
/// zero. `None` outside the range of the temperature table.
pub fn expected_log_ratios(bp_rp: f64) -> Option<[f32; 2]> {
    let star = black_body_log_ratios(temperature_from_bp_rp(bp_rp)?);
    let white = black_body_log_ratios(WHITE_TEMPERATURE_K);
    Some([(star[0] - white[0]) as f32, (star[1] - white[1]) as f32])
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct RefStar {
    x: f32,
    y: f32,
    mag: f32,
    /// `None`: no usable colour; the star still counts as a neighbour.
    expected: Option<[f32; 2]>,
}

/// Catalog stars of one plate-solved frame with the colours they should have.
#[derive(Clone, Debug, PartialEq)]
pub struct StarColorRefs {
    width: u32,
    height: u32,
    match_px: f32,
    /// Sorted by `x`.
    stars: Vec<RefStar>,
}

impl StarColorRefs {
    /// The catalog stars inside a `width` x `height` frame that `sol` was solved on.
    pub fn new(sol: &PlateSolution, catalog: &StarCatalog, width: u32, height: u32) -> Self {
        let camera = SolveCamera {
            width,
            height,
            focal_px: sol.focal_px,
            k1: sol.k1,
            pp_shift: sol.pp_shift_px,
        };
        let rot = sol.rotation_matrix();
        let (cx, cy) = camera.image_center();
        let center = Vector3::from(camera.ray(cx, cy));
        let (w, h) = (width as f64, height as f64);
        let radius = [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)]
            .into_iter()
            .map(|(x, y)| center.dot(&Vector3::from(camera.ray(x, y))).clamp(-1.0, 1.0).acos())
            .fold(0.0, f64::max);
        let to_camera = rot.transpose();
        // One entry per step of the catalog's colour byte.
        let expected: Vec<Option<[f32; 2]>> = (i8::MIN..=i8::MAX)
            .map(|c| (c != BP_RP_MISSING).then(|| expected_log_ratios(c as f64 * BP_RP_STEP)).flatten())
            .collect();
        let mut stars: Vec<RefStar> = catalog
            .cone((rot * center).into(), radius + 0.01, None)
            .into_iter()
            .filter_map(|i| {
                let (x, y) = camera.project((to_camera * Vector3::from(catalog.vector(i, None))).into())?;
                (x >= -0.5 && y >= -0.5 && x < w - 0.5 && y < h - 0.5).then(|| RefStar {
                    x: x as f32,
                    y: y as f32,
                    mag: catalog.magnitude(i) as f32,
                    expected: expected[(catalog.stars[i].bp_rp as i16 + 128) as usize],
                })
            })
            .collect();
        stars.sort_by(|a, b| a.x.total_cmp(&b.x));
        Self { width, height, match_px: 2.0 * sol.residual_p95_px as f32, stars }
    }

    pub fn len(&self) -> usize {
        self.stars.len()
    }

    pub fn is_empty(&self) -> bool {
        self.stars.is_empty()
    }

    /// Expected colours for stars measured at `positions` in a `width` x `height` copy of the
    /// solved frame (the frame itself or a downsampled proxy), with flux windows of
    /// `half_window` pixels to each side. A catalog star is given to the nearest measured star
    /// only; stars that share their light with a neighbour get `None`.
    pub(crate) fn match_colors(
        &self,
        positions: &[(f32, f32)],
        width: u32,
        height: u32,
        half_window: i32,
    ) -> Vec<Option<[f32; 2]>> {
        let sx = width as f32 / self.width as f32;
        let sy = height as f32 / self.height as f32;
        let at = |s: &RefStar| ((s.x + 0.5) * sx - 0.5, (s.y + 0.5) * sy - 0.5);
        let tol = (self.match_px * sx.max(sy)).clamp(MATCH_MIN_PX, MATCH_MAX_PX);
        // Indices and squared distances of catalog stars within `r` of a point.
        let near = |x: f32, y: f32, r: f32| {
            let start = self.stars.partition_point(|s| at(s).0 < x - r);
            self.stars[start..]
                .iter()
                .enumerate()
                .take_while(move |(_, s)| at(s).0 <= x + r)
                .filter_map(move |(k, s)| {
                    let (px, py) = at(s);
                    let d2 = (px - x).powi(2) + (py - y).powi(2);
                    (d2 <= r * r).then_some((start + k, d2))
                })
        };
        let nearest: Vec<Option<(usize, f32)>> = positions
            .iter()
            .map(|&(x, y)| near(x, y, tol).min_by(|a, b| a.1.total_cmp(&b.1)))
            .collect();
        let mut owner: std::collections::HashMap<usize, (usize, f32)> = std::collections::HashMap::new();
        for (p, hit) in nearest.iter().enumerate() {
            if let Some((r, d2)) = *hit {
                let best = owner.entry(r).or_insert((p, d2));
                if d2 < best.1 {
                    *best = (p, d2);
                }
            }
        }
        nearest
            .iter()
            .enumerate()
            .map(|(p, hit)| {
                let (r, _) = (*hit)?;
                if owner[&r].0 != p {
                    return None;
                }
                let star = &self.stars[r];
                let (x, y) = at(star);
                let blended = near(x, y, half_window as f32 + BLEND_MARGIN_PX)
                    .any(|(k, _)| k != r && self.stars[k].mag < star.mag + BLEND_MAG);
                star.expected.filter(|_| !blended)
            })
            .collect()
    }
}

/// Colour cast `[ln(R/G), ln(B/G)]` from `(expected, measured)` colours: the measured colour of
/// a white (G2V) star, read from a robust line through all stars.
///
/// The slope is fitted because a camera's colours are not black-body colours: on real frames
/// `ln(B/G)` rises only half as fast as expected. The median of measured minus expected would
/// then depend on the mix of stars in the field.
pub(crate) fn fit_cast(pairs: &[([f32; 2], [f32; 2])]) -> [f32; 2] {
    std::array::from_fn(|c| {
        let mut points: Vec<(f32, f32)> = pairs.iter().map(|(e, m)| (e[c], m[c])).collect();
        points.sort_by(|a, b| a.0.total_cmp(&b.0));
        // Theil's incomplete method: each star of the lower half with its partner in the upper.
        let half = points.len() / 2;
        let mut slopes: Vec<f32> = points
            .iter()
            .zip(&points[points.len() - half..])
            .filter(|(a, b)| b.0 - a.0 > MIN_COLOR_SPREAD)
            .map(|(a, b)| (b.1 - a.1) / (b.0 - a.0))
            .collect();
        let slope = if slopes.len() < MIN_SLOPE_PAIRS {
            1.0
        } else {
            fast_median(&mut slopes).clamp(0.2, 1.5)
        };
        fast_median(&mut points.iter().map(|p| p.1 - slope * p.0).collect::<Vec<_>>())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refs(stars: &[(f32, f32, f32, Option<[f32; 2]>)]) -> StarColorRefs {
        let mut stars: Vec<RefStar> = stars
            .iter()
            .map(|&(x, y, mag, expected)| RefStar { x, y, mag, expected })
            .collect();
        stars.sort_by(|a, b| a.x.total_cmp(&b.x));
        StarColorRefs { width: 400, height: 200, match_px: 1.0, stars }
    }

    /// CIE standard illuminant A is a black body at 2856 K: x = 0.44757, y = 0.40745.
    #[test]
    fn black_body_matches_illuminant_a() {
        let [x, y, z] = black_body_xyz(2856.0);
        let sum = x + y + z;
        assert!((x / sum - 0.44757).abs() < 0.004, "x {}", x / sum);
        assert!((y / sum - 0.40745).abs() < 0.004, "y {}", y / sum);
    }

    #[test]
    fn temperatures_follow_the_table_and_stop_at_its_ends() {
        assert_eq!(temperature_from_bp_rp(0.823), Some(5770.0));
        assert!((temperature_from_bp_rp(1.22).unwrap() - 4850.0).abs() < 1.0);
        assert_eq!(temperature_from_bp_rp(-0.1), None);
        assert_eq!(temperature_from_bp_rp(2.6), None);
        assert_eq!(temperature_from_bp_rp(f64::NAN), None);
    }

    #[test]
    fn a_solar_star_is_white_hot_stars_are_blue_and_cool_stars_red() {
        let sun = expected_log_ratios(0.823).unwrap();
        assert!(sun[0].abs() < 1e-5 && sun[1].abs() < 1e-5);
        let hot = expected_log_ratios(0.0).unwrap();
        assert!(hot[0] < -0.1 && hot[1] > 0.1, "{hot:?}");
        let cool = expected_log_ratios(2.0).unwrap();
        assert!(cool[0] > 0.2 && cool[1] < -0.4, "{cool:?}");
    }

    #[test]
    fn matching_is_one_to_one_and_scales_to_a_proxy() {
        let r = refs(&[(100.0, 50.0, 5.0, Some([0.1, 0.2])), (300.0, 150.0, 5.0, None)]);
        let full = r.match_colors(&[(101.0, 50.0), (100.2, 50.0), (300.0, 150.0), (200.0, 9.0)], 400, 200, 2);
        assert_eq!(full, vec![None, Some([0.1, 0.2]), None, None]);
        let half = r.match_colors(&[(49.75, 24.75)], 200, 100, 2);
        assert_eq!(half, vec![Some([0.1, 0.2])]);
    }

    #[test]
    fn the_cast_does_not_depend_on_the_star_mix() {
        // A camera with colours half as strong as expected and a cast of +0.2 / -0.1. One field
        // is mostly red stars, the other mostly blue; a tenth of each kind is matched wrongly.
        let field = |red_share: usize| -> Vec<([f32; 2], [f32; 2])> {
            (0..200)
                .map(|i| {
                    let side = if i % 10 < red_share { 0.3 } else { -0.3 };
                    let e = side + 0.002 * (i % 50) as f32;
                    let wrong = if (i / 10) % 10 == 9 { 0.8 } else { 0.0 };
                    ([e, -e], [0.2 + 0.5 * e + wrong, -0.1 - 0.5 * e])
                })
                .collect()
        };
        for share in [2, 5, 8] {
            let cast = fit_cast(&field(share));
            assert!((cast[0] - 0.2).abs() < 0.05, "share {share}: {cast:?}");
            assert!((cast[1] + 0.1).abs() < 0.01, "share {share}: {cast:?}");
        }
    }

    /// Frame, catalog stars and tint of a synthetic solved field.
    fn tinted_field(tint: [f32; 3]) -> (crate::LinearImage, StarColorRefs) {
        use crate::platesolve::{rotation_looking_at, synthetic::synthetic_catalog};
        let rot = rotation_looking_at(280.0, 40.0, 10.0);
        let sol = PlateSolution {
            rotation: std::array::from_fn(|r| std::array::from_fn(|c| rot[(r, c)])),
            focal_px: 1000.0,
            k1: -0.02,
            pp_shift_px: (4.0, -3.0),
            center_ra_deg: 280.0,
            center_dec_deg: 40.0,
            roll_deg: 10.0,
            fov_deg: (62.0, 44.0),
            matched: 100,
            log_odds: 100.0,
            fit_px: 0.3,
            residual_p95_px: 0.6,
            catalog_version: String::new(),
            hinted: false,
            tried: 1,
            elapsed_ms: 1,
        };
        let (w, h) = (1200u32, 800u32);
        let refs = StarColorRefs::new(&sol, synthetic_catalog(), w, h);
        let mut light = vec![[0.05f32; 3]; (w * h) as usize];
        for s in &refs.stars {
            let Some(e) = s.expected else { continue };
            let amp = (0.3 * 10f32.powf(-0.4 * (s.mag - 6.0))).min(0.5);
            for y in (s.y as i32 - 6).max(0)..(s.y as i32 + 7).min(h as i32) {
                for x in (s.x as i32 - 6).max(0)..(s.x as i32 + 7).min(w as i32) {
                    let d2 = (x as f32 - s.x).powi(2) + (y as f32 - s.y).powi(2);
                    let v = amp * (-d2 / 2.9).exp();
                    let px = &mut light[(y as u32 * w + x as u32) as usize];
                    for (c, ratio) in [e[0].exp(), 1.0, e[1].exp()].into_iter().enumerate() {
                        px[c] += v * ratio * tint[c];
                    }
                }
            }
        }
        let mut img = crate::LinearImage::new_zeroed(w, h);
        for (i, px) in light.into_iter().enumerate() {
            img.set_rgb_f32(i as u32 % w, i as u32 / w, px);
        }
        (img, refs)
    }

    #[test]
    fn photometric_calibration_brings_tinted_stars_back_to_catalog_colours() {
        use crate::astro::{apply_astro_with_refs, AstroConfig, AstroState, StarColorMode};
        let tint = [0.8f32, 1.0, 1.25];
        let (img, refs) = tinted_field(tint);
        let mut cfg = AstroConfig { color_calibration_enabled: true, ..Default::default() };
        let run = |cfg: &AstroConfig, refs: Option<&StarColorRefs>| {
            let mut state = AstroState::default();
            let mut out = img.clone();
            apply_astro_with_refs(&mut out, None, cfg, &mut state, refs);
            (out, state.star_color().unwrap())
        };
        let (free, r) = run(&cfg, Some(&refs));
        assert_eq!(r.method, Some(StarColorMode::CatalogFree), "catalog stars are ignored in this mode");

        cfg.star_color_mode = StarColorMode::Photometric;
        let (_, r) = run(&cfg, Some(&refs));
        assert_eq!(r.method, Some(StarColorMode::Photometric));
        assert!(r.stars >= 50, "{} stars", r.stars);
        for c in [0, 2] {
            let left = r.gain[c] * tint[c] / r.gain[1];
            assert!((left - 1.0).abs() < 0.04, "channel {c}: {left}");
        }

        // No solution, or a solution with too few stars: exactly the catalog-free result.
        let few = StarColorRefs { stars: refs.stars[..10].to_vec(), ..refs.clone() };
        for refs in [None, Some(&few)] {
            let (out, r) = run(&cfg, refs);
            assert_eq!(r.method, Some(StarColorMode::CatalogFree));
            assert!(out.data == free.data);
        }
    }

    #[test]
    fn a_star_blended_with_a_bright_neighbour_is_not_used() {
        let c = Some([0.0, 0.0]);
        let bright = refs(&[(100.0, 50.0, 5.0, c), (103.0, 50.0, 6.0, None)]);
        assert_eq!(bright.match_colors(&[(100.0, 50.0)], 400, 200, 2), vec![None]);
        let faint = refs(&[(100.0, 50.0, 5.0, c), (103.0, 50.0, 8.0, None)]);
        assert_eq!(faint.match_colors(&[(100.0, 50.0)], 400, 200, 2), vec![c]);
    }
}
