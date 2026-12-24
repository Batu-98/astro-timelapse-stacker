use crate::calibration::fast_median;
use crate::error::{Result, TlError};
use crate::lens::{fit_lens, CalibrationFrame, Lens, LensWarp};
use crate::stars::Star;
use nalgebra::{Matrix3, SMatrix};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Configuration for star alignment & wide-angle distortion compensation.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct AlignConfig {
    /// Enable local 2D displacement mesh after global homography to correct wide-angle corner trails.
    pub enable_local_mesh: bool,
    /// Maximum allowed global homography inlier distance in pixels during RANSAC.
    pub ransac_inlier_px: f32,
    /// Maximum allowed residual distance (pixels) when gathering stars for the local wide-angle mesh.
    pub mesh_inlier_px: f32,
    /// Number of horizontal control points in the local distortion mesh (default: 16).
    pub mesh_cols: usize,
    /// Number of vertical control points in the local distortion mesh (default: 12).
    pub mesh_rows: usize,
}

impl Default for AlignConfig {
    fn default() -> Self {
        Self {
            enable_local_mesh: true,
            ransac_inlier_px: 3.0,
            mesh_inlier_px: 8.0,
            mesh_cols: 16,
            mesh_rows: 12,
        }
    }
}

/// Smooth 2D residual displacement mesh evaluated after global homography.
#[derive(Clone, Debug)]
pub struct LocalMesh {
    pub cols: usize,
    pub rows: usize,
    pub width: f32,
    pub height: f32,
    /// Row-major `(dx, dy)` offsets at each grid control node.
    pub offsets: Vec<(f32, f32)>,
}

impl LocalMesh {
    #[inline]
    pub fn sample(&self, x: f32, y: f32) -> (f32, f32) {
        let u = (x / self.width.max(1.0)).clamp(0.0, 1.0) * (self.cols - 1) as f32;
        let v = (y / self.height.max(1.0)).clamp(0.0, 1.0) * (self.rows - 1) as f32;
        let x0 = (u.floor() as usize).min(self.cols - 2);
        let y0 = (v.floor() as usize).min(self.rows - 2);
        let wx = u - x0 as f32;
        let wy = v - y0 as f32;

        let p00 = self.offsets[y0 * self.cols + x0];
        let p10 = self.offsets[y0 * self.cols + (x0 + 1)];
        let p01 = self.offsets[(y0 + 1) * self.cols + x0];
        let p11 = self.offsets[(y0 + 1) * self.cols + (x0 + 1)];

        let dx_top = p00.0 + (p10.0 - p00.0) * wx;
        let dx_bot = p01.0 + (p11.0 - p01.0) * wx;
        let dy_top = p00.1 + (p10.1 - p00.1) * wx;
        let dy_bot = p01.1 + (p11.1 - p01.1) * wx;

        (dx_top + (dx_bot - dx_top) * wy, dy_top + (dy_bot - dy_top) * wy)
    }
}

/// Complete backward transform mapping reference pixel `(x_ref, y_ref)` -> source pixel `(x_src, y_src)`.
#[derive(Clone, Debug)]
pub struct StarTransform {
    /// 3x3 projective homography matrix (ref -> src).
    pub homography: Matrix3<f64>,
    /// Optional wide-angle local distortion residual mesh.
    pub local_mesh: Option<LocalMesh>,
    /// Number of matched star inliers used to fit this transform.
    pub inlier_count: usize,
    /// Post-fit RMS alignment residual error in pixels.
    pub rms_error_px: f32,
    /// Takes the place of the homography when the lens is known. Single images only: the GPU
    /// shaders do not know it.
    pub(crate) lens: Option<LensWarp>,
}

impl StarTransform {
    pub fn identity() -> Self {
        Self {
            homography: Matrix3::identity(),
            local_mesh: None,
            inlier_count: 0,
            rms_error_px: 0.0,
            lens: None,
        }
    }

    #[inline]
    pub fn map_point(&self, x: f32, y: f32) -> (f32, f32) {
        /// Far outside of any image.
        const NOWHERE: (f64, f64) = (-1.0e9, -1.0e9);
        let (hx, hy) = match &self.lens {
            None => apply_homography(&self.homography, x as f64, y as f64),
            Some(lens) => lens.map(x as f64, y as f64).unwrap_or(NOWHERE),
        };
        if let Some(mesh) = &self.local_mesh {
            let (dx, dy) = mesh.sample(x, y);
            (hx as f32 + dx, hy as f32 + dy)
        } else {
            (hx as f32, hy as f32)
        }
    }
}

#[inline]
fn apply_homography(h: &Matrix3<f64>, x: f64, y: f64) -> (f64, f64) {
    let vx = h[(0, 0)] * x + h[(0, 1)] * y + h[(0, 2)];
    let vy = h[(1, 0)] * x + h[(1, 1)] * y + h[(1, 2)];
    let vz = h[(2, 0)] * x + h[(2, 1)] * y + h[(2, 2)];
    let w = if vz.abs() > 1e-12 { vz } else { 1e-12 };
    (vx / w, vy / w)
}

/// Whether to keep the lens for a frame, from the stars within 1 px with and without it.
fn lens_holds(with: usize, without: usize) -> bool {
    // As many stars as a rotation needs in `align_through`.
    with >= 6 && 10 * with >= 9 * without
}

fn map_f64(tf: &StarTransform, x: f64, y: f64) -> (f64, f64) {
    let (x, y) = tf.map_point(x as f32, y as f32);
    (x as f64, y as f64)
}

/// Fewest matches that show two frames hold the same stars.
///
/// Any four pairs fit a homography exactly, and unrelated stars match by chance, the more so the
/// more stars there are. In a small frame full of stars the mesh also pulls chance pairs into
/// place, so the pairs expected by chance within its radius come on top.
fn min_matches(ref_stars: usize, src_stars: usize, width: u32, height: u32, cfg: &AlignConfig) -> usize {
    let (few, many) = (ref_stars.min(src_stars), ref_stars.max(src_stars));
    let radius = if cfg.enable_local_mesh {
        cfg.mesh_inlier_px.max(cfg.ransac_inlier_px)
    } else {
        cfg.ransac_inlier_px
    } as f64;
    let per_star = many as f64 * std::f64::consts::PI * radius * radius / (width as f64 * height as f64).max(1.0);
    let by_chance = few as f64 * (1.0 - (-per_star).exp());
    (few / 20).max((many / 2).clamp(5, 10)) + by_chance as usize
}

/// An error when `transform` rests on fewer matches than [`min_matches`].
fn enough_matches(
    transform: StarTransform,
    ref_stars: &[Star],
    src_stars: &[Star],
    width: u32,
    height: u32,
    cfg: &AlignConfig,
) -> Result<StarTransform> {
    let needed = min_matches(ref_stars.len(), src_stars.len(), width, height, cfg);
    if transform.inlier_count < needed {
        return Err(TlError::Alignment(format!(
            "Only {} stars match the reference; need at least {needed}",
            transform.inlier_count
        )));
    }
    Ok(transform)
}

/// Stars this close to two others may belong to a trail.
const NEAR_PX: f32 = 12.0;
/// Fewer of them than this are taken for real stars at first.
const TRAIL_STARS: usize = 20;

/// Whether `stars` holds a trail, when `clean` of them are not close to two others: more than a
/// frame this full of stars has by chance.
fn has_trail(stars: usize, clean: usize, width: u32, height: u32) -> bool {
    let near = stars as f64 * std::f64::consts::PI * (NEAR_PX as f64).powi(2) / (width as f64 * height as f64).max(1.0);
    let by_chance = stars as f64 * (1.0 - (-near).exp() * (1.0 + near));
    (stars - clean) as f64 > TRAIL_STARS as f64 + 2.0 * by_chance
}

/// `stars` without rows of false ones. A satellite or aircraft trail is detected as hundreds of
/// bright stars a few pixels apart, which would take the place of the real ones in the matching.
/// Real stars seldom have two others this close.
fn without_trails(stars: &[Star]) -> Vec<Star> {
    let near = |a: &Star, b: &Star| (a.x - b.x).powi(2) + (a.y - b.y).powi(2) < NEAR_PX * NEAR_PX;
    stars
        .iter()
        // The star itself counts too.
        .filter(|a| stars.iter().filter(|b| near(a, b)).take(3).count() < 3)
        .copied()
        .collect()
}

/// Estimate the backward transform from `ref_stars` to `src_stars`.
/// Uses geometric triangle-hash matching + spatial proximity RANSAC, refines a global
/// projective homography, and optionally fits a regularized wide-angle local distortion mesh.
///
/// Fails when too few stars match to tell the result from chance.
pub fn align_stars(
    ref_stars: &[Star],
    src_stars: &[Star],
    width: u32,
    height: u32,
    cfg: &AlignConfig,
) -> Result<StarTransform> {
    let (ref_clean, src_clean) = (without_trails(ref_stars), without_trails(src_stars));
    let cleaned = || align_all(&ref_clean, &src_clean, width, height, cfg);
    // The stars of a trail are so dense that even a wrong transform finds matches among them.
    if has_trail(ref_stars.len(), ref_clean.len(), width, height)
        || has_trail(src_stars.len(), src_clean.len(), width, height)
    {
        return cleaned();
    }
    let first = align_all(ref_stars, src_stars, width, height, cfg);
    if first.is_ok() || (ref_clean.len(), src_clean.len()) == (ref_stars.len(), src_stars.len()) {
        return first;
    }
    cleaned().or(first)
}

/// [`align_stars`] with the stars as they are.
fn align_all(
    ref_stars: &[Star],
    src_stars: &[Star],
    width: u32,
    height: u32,
    cfg: &AlignConfig,
) -> Result<StarTransform> {
    if ref_stars.len() < 4 || src_stars.len() < 4 {
        return Err(TlError::Alignment(format!(
            "Not enough stars detected (ref={}, src={}); need at least 4",
            ref_stars.len(),
            src_stars.len()
        )));
    }

    let diag = ((width as f32).hypot(height as f32)).max(1.0);

    // 1. Gather candidate star pairs using both triangle invariants AND proximity pairs
    let mut candidates = match_triangles(ref_stars, src_stars);

    // Also add nearest-neighbor proximity candidates (fast & accurate for consecutive timelapse frames)
    let max_shift = diag * 0.10;
    let max_shift_sq = max_shift * max_shift;
    let prox_limit = ref_stars.len().min(120);
    for (ri, rs) in ref_stars.iter().take(prox_limit).enumerate() {
        let mut best_si = None;
        let mut best_d2 = max_shift_sq;
        for (si, ss) in src_stars.iter().take(200).enumerate() {
            let dx = rs.x - ss.x;
            let dy = rs.y - ss.y;
            let d2 = dx * dx + dy * dy;
            if d2 < best_d2 {
                best_d2 = d2;
                best_si = Some(si);
            }
        }
        if let Some(si) = best_si {
            if !candidates.contains(&(ri, si)) {
                candidates.push((ri, si));
            }
        }
    }

    if candidates.len() < 4 {
        return Err(TlError::Alignment(format!(
            "Too few candidate star matches ({})",
            candidates.len()
        )));
    }

    // 2. RANSAC over Similarity (2-point) and Homography (4-point) models
    // Use top 120 stars during RANSAC iterations for <5ms alignment speed, then refine on ALL stars.
    let ransac_ref = &ref_stars[..ref_stars.len().min(120)];
    let ransac_src = &src_stars[..src_stars.len().min(160)];

    let mut best_h = Matrix3::<f64>::identity();
    let mut best_inliers: Vec<(usize, usize)> = Vec::new();
    let inlier_thresh_sq = (cfg.ransac_inlier_px.max(1.5) as f64).powi(2);

    let mut rng = SimpleRng::new(0x5EED_CAFE_1234_5678);
    let n_cand = candidates.len();

    // 2a. 2-point Similarity RANSAC (robust even with 90% false matches)
    let sim_iters = (n_cand * 6).clamp(150, 900);
    for _ in 0..sim_iters {
        let i0 = rng.gen_range(n_cand);
        let i1 = rng.gen_range(n_cand);
        if i0 == i1 {
            continue;
        }
        let (r0, s0) = candidates[i0];
        let (r1, s1) = candidates[i1];
        if r0 == r1 || s0 == s1 {
            continue;
        }
        if let Some(h) = fit_similarity_2pt(
            (ref_stars[r0].x as f64, ref_stars[r0].y as f64),
            (ref_stars[r1].x as f64, ref_stars[r1].y as f64),
            (src_stars[s0].x as f64, src_stars[s0].y as f64),
            (src_stars[s1].x as f64, src_stars[s1].y as f64),
        ) {
            let inliers = collect_all_inliers(&h, ransac_ref, ransac_src, inlier_thresh_sq * 2.25);
            if inliers.len() > best_inliers.len() {
                best_inliers = inliers;
                best_h = h;
            }
        }
    }

    // 2b. 4-point Homography RANSAC from candidates (or from similarity inliers if enough found)
    let pool = if best_inliers.len() >= 8 {
        best_inliers.clone()
    } else {
        candidates.clone()
    };
    let n_pool = pool.len();
    if n_pool >= 4 {
        let hom_iters = (n_pool * 4).clamp(100, 450);
        for _ in 0..hom_iters {
            let mut idxs = [0usize; 4];
            let mut ok = true;
            for k in 0..4 {
                let pick = rng.gen_range(n_pool);
                if idxs[..k].contains(&pick) {
                    ok = false;
                    break;
                }
                idxs[k] = pick;
            }
            if !ok {
                continue;
            }
            let pairs: [((f64, f64), (f64, f64)); 4] = std::array::from_fn(|k| {
                let (ri, si) = pool[idxs[k]];
                (
                    (ref_stars[ri].x as f64, ref_stars[ri].y as f64),
                    (src_stars[si].x as f64, src_stars[si].y as f64),
                )
            });
            if let Some(h) = fit_homography_dlt(&pairs) {
                let inliers = collect_all_inliers(&h, ransac_ref, ransac_src, inlier_thresh_sq);
                if inliers.len() > best_inliers.len() {
                    best_inliers = inliers;
                    best_h = h;
                }
            }
        }
    }

    if best_inliers.len() < 4 {
        return Err(TlError::Alignment(format!(
            "RANSAC failed to find consistent star alignment (only {} inliers)",
            best_inliers.len()
        )));
    }

    let transform = refine_transform(best_h, ref_stars, src_stars, width, height, cfg);
    enough_matches(transform, ref_stars, src_stars, width, height, cfg)
}

/// Refine a rough homography on all stars, fit the optional mesh and measure the RMS error.
fn refine_transform(
    mut best_h: Matrix3<f64>,
    ref_stars: &[Star],
    src_stars: &[Star],
    width: u32,
    height: u32,
    cfg: &AlignConfig,
) -> StarTransform {
    // 3. Iteratively refine global projective homography over all inliers (IRLS-style)
    for round in 0..3 {
        let radius = if round == 0 {
            cfg.ransac_inlier_px.max(2.5) as f64 * 1.5
        } else {
            cfg.ransac_inlier_px.max(2.0) as f64
        };
        let inliers = collect_all_inliers(&best_h, ref_stars, src_stars, radius * radius);
        if inliers.len() >= 4 {
            let pts: Vec<((f64, f64), (f64, f64))> = inliers
                .iter()
                .map(|&(ri, si)| {
                    (
                        (ref_stars[ri].x as f64, ref_stars[ri].y as f64),
                        (src_stars[si].x as f64, src_stars[si].y as f64),
                    )
                })
                .collect();
            if let Some(refined) = fit_homography_dlt(&pts) {
                best_h = refined;
            }
        }
    }

    // 4. Optional Wide-Angle Local Distortion Mesh
    // Gather wider-tolerance inliers so corners with 3-7px radial distortion are captured cleanly!
    let mesh_thresh_sq = (cfg.mesh_inlier_px.max(cfg.ransac_inlier_px) as f64).powi(2);
    let mesh_pairs = collect_all_inliers(&best_h, ref_stars, src_stars, mesh_thresh_sq);

    let local_mesh = if cfg.enable_local_mesh && mesh_pairs.len() >= 12 {
        fit_local_mesh(
            |x, y| apply_homography(&best_h, x, y),
            ref_stars,
            src_stars,
            &mesh_pairs,
            width,
            height,
            cfg,
        )
    } else {
        None
    };

    let transform = StarTransform {
        homography: best_h,
        local_mesh,
        inlier_count: 0,
        rms_error_px: 0.0,
        lens: None,
    };
    measured(transform, ref_stars, src_stars, cfg)
}

/// The transform with its match count and RMS error filled in.
fn measured(
    transform: StarTransform,
    ref_stars: &[Star],
    src_stars: &[Star],
    cfg: &AlignConfig,
) -> StarTransform {
    // Measure 1-to-1 post-fit RMS error across matched inliers using the full transform
    let eval_thresh_sq = (cfg.ransac_inlier_px.max(2.5) as f64).powi(2);
    let mut candidates: Vec<(f64, usize)> = Vec::with_capacity(ref_stars.len());
    for rs in ref_stars {
        let (mx, my) = transform.map_point(rs.x, rs.y);
        let mut best_d2 = eval_thresh_sq;
        let mut best_si = usize::MAX;
        for (si, ss) in src_stars.iter().enumerate() {
            let dx = (mx - ss.x) as f64;
            let dy = (my - ss.y) as f64;
            let d2 = dx * dx + dy * dy;
            if d2 < best_d2 {
                best_d2 = d2;
                best_si = si;
            }
        }
        if best_si != usize::MAX {
            candidates.push((best_d2, best_si));
        }
    }
    candidates.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));

    let mut used_src = vec![false; src_stars.len()];
    let mut sum_sq = 0.0f64;
    let mut final_count = 0usize;
    for (d2, si) in candidates {
        if !used_src[si] {
            used_src[si] = true;
            sum_sq += d2;
            final_count += 1;
        }
    }
    let rms = if final_count > 0 {
        (sum_sq / final_count as f64).sqrt() as f32
    } else {
        0.0
    };

    StarTransform {
        inlier_count: final_count,
        rms_error_px: rms,
        ..transform
    }
}

/// Aligns a long run of frames to one reference, walking away from it frame by frame.
///
/// Matching the reference directly becomes unreliable when the sky has moved far, and may then
/// return a wrong transform with a handful of matches. Here the last aligned frame predicts the
/// transform, which is refined against the reference itself, so errors do not add up.
pub(crate) struct GuidedAligner<'a> {
    ref_stars: &'a [Star],
    width: u32,
    height: u32,
    cfg: AlignConfig,
    /// Stars of the last aligned frame and its homography from the reference.
    last: Option<(Vec<Star>, Matrix3<f64>)>,
    lens: Option<Arc<Lens>>,
}

impl<'a> GuidedAligner<'a> {
    pub(crate) fn new(ref_stars: &'a [Star], width: u32, height: u32, cfg: AlignConfig) -> Self {
        Self {
            ref_stars,
            width,
            height,
            cfg,
            last: None,
            lens: None,
        }
    }

    /// Find the lens from some frames of the sequence. It is used from now on if it places more
    /// stars well than the alignment without it. Returns whether it is.
    pub(crate) fn calibrate(&mut self, frames: &[CalibrationFrame]) -> bool {
        let Some(lens) = fit_lens(self.ref_stars, frames, self.width, self.height) else {
            return false;
        };
        let lens = Arc::new(lens);
        let (mut with, mut without) = (0, 0);
        for f in frames {
            without += self.stars_in_place(&f.rough, &f.stars);
            with += self
                .align_through(&lens, &f.rough, &f.stars)
                .map_or(0, |tf| self.stars_in_place(&tf, &f.stars));
        }
        log::info!("Stars within 1 px: {with} with the lens, {without} without");
        if with > without {
            self.lens = Some(lens);
        }
        self.lens.is_some()
    }

    fn stars_in_place(&self, tf: &StarTransform, stars: &[Star]) -> usize {
        pair_stars(self.ref_stars, stars, 1.0, |x, y| Some(map_f64(tf, x, y))).len()
    }

    /// With a known lens only the rotation of the camera is open. The mesh takes up the small
    /// rest, such as the refraction of the air near the horizon.
    fn align_through(
        &self,
        lens: &Arc<Lens>,
        rough: &StarTransform,
        stars: &[Star],
    ) -> Option<StarTransform> {
        let fit = |pairs: &[(usize, usize)]| -> Option<LensWarp> {
            if pairs.len() < 6 {
                return None;
            }
            let pairs: Vec<_> =
                pairs.iter().map(|&(r, s)| (&self.ref_stars[r], &stars[s])).collect();
            LensWarp::fit(lens, &pairs)
        };
        let mut warp = fit(&pair_stars(self.ref_stars, stars, 4.0, |x, y| {
            Some(map_f64(rough, x, y))
        }))?;
        for radius in [8.0f64, 4.0, 3.0, 3.0] {
            warp = fit(&pair_stars(self.ref_stars, stars, radius * radius, |x, y| warp.map(x, y)))?;
        }
        let mut tf = StarTransform {
            local_mesh: None,
            lens: Some(warp),
            ..rough.clone()
        };
        // The lens is right to a fraction of a pixel: a wider radius would only add wrong pairs.
        let base = |x, y| map_f64(&tf, x, y);
        let pairs = pair_stars(self.ref_stars, stars, 9.0, |x, y| Some(base(x, y)));
        let mesh =
            fit_local_mesh(base, self.ref_stars, stars, &pairs, self.width, self.height, &self.cfg);
        tf.local_mesh = mesh;
        Some(measured(tf, self.ref_stars, stars, &self.cfg))
    }

    /// Continue from the reference again, for frames on its other side.
    pub(crate) fn restart(&mut self) {
        self.last = None;
    }

    /// Transform from the reference to the frame with these stars.
    pub(crate) fn align(&mut self, stars: Vec<Star>) -> Result<StarTransform> {
        let (w, h) = (self.width, self.height);
        let predicted = self
            .predict(&stars)
            .and_then(|p| enough_matches(self.refine(p, &stars), self.ref_stars, &stars, w, h, &self.cfg).ok());
        let transform = match predicted {
            Some(tf) => tf,
            None => align_stars(self.ref_stars, &stars, w, h, &self.cfg)?,
        };
        let through_lens = self
            .lens
            .as_ref()
            .and_then(|lens| self.align_through(lens, &transform, &stars))
            .filter(|tf| {
                // Most stars are far from the corners, so a few more or less say nothing.
                let (with, without) =
                    (self.stars_in_place(tf, &stars), self.stars_in_place(&transform, &stars));
                lens_holds(with, without)
            });
        if self.lens.is_some() && through_lens.is_none() {
            log::info!("The lens does not fit a frame: aligned without it");
        }
        self.last = Some((stars, transform.homography));
        Ok(through_lens.unwrap_or(transform))
    }

    fn predict(&self, stars: &[Star]) -> Option<Matrix3<f64>> {
        let (last_stars, last_h) = self.last.as_ref()?;
        let step = align_stars(last_stars, stars, self.width, self.height, &self.cfg).ok()?;
        Some(step.homography * last_h)
    }

    /// The prediction ignores the lens distortion, so matching starts with a wider radius.
    fn refine(&self, mut h: Matrix3<f64>, stars: &[Star]) -> StarTransform {
        for radius in [8.0f64, 5.0] {
            let pairs: Vec<PointPair> =
                collect_all_inliers(&h, self.ref_stars, stars, radius * radius)
                    .into_iter()
                    .map(|(ri, si)| {
                        let (r, s) = (&self.ref_stars[ri], &stars[si]);
                        ((r.x as f64, r.y as f64), (s.x as f64, s.y as f64))
                    })
                    .collect();
            if pairs.len() < 4 {
                break;
            }
            if let Some(better) = fit_homography_dlt(&pairs) {
                h = better;
            }
        }
        refine_transform(h, self.ref_stars, stars, self.width, self.height, &self.cfg)
    }
}

/// Fit a regularized, smooth 2D displacement grid using iterative Gaussian RBF boosting
/// on the star residuals after the `base` mapping, with spatial-neighbor vector consistency filtering
/// so false star matches can never distort the wide-angle lens mesh.
fn fit_local_mesh(
    base: impl Fn(f64, f64) -> (f64, f64),
    ref_stars: &[Star],
    src_stars: &[Star],
    pairs: &[(usize, usize)],
    width: u32,
    height: u32,
    cfg: &AlignConfig,
) -> Option<LocalMesh> {
    let (cols, rows) = (cfg.mesh_cols.max(4), cfg.mesh_rows.max(4));
    // Compute raw residual vectors (src - base(ref))
    let mut raw_pts: Vec<(f32, f32, f32, f32)> = Vec::with_capacity(pairs.len());
    for &(ri, si) in pairs {
        let rx = ref_stars[ri].x;
        let ry = ref_stars[ri].y;
        let (hx, hy) = base(rx as f64, ry as f64);
        let dx = src_stars[si].x - hx as f32;
        let dy = src_stars[si].y - hy as f32;
        raw_pts.push((rx, ry, dx, dy));
    }

    if raw_pts.len() < 12 {
        return None;
    }

    // Spatial-neighbor consistency filter: real lens distortion varies smoothly across the image,
    // so each valid star's residual vector must agree with the median residual of its K nearest neighbors.
    let mut res_pts: Vec<(f32, f32, f32, f32)> = Vec::with_capacity(raw_pts.len());
    let k_nn = 6usize.min(raw_pts.len() - 1);
    for (i, &(x, y, dx, dy)) in raw_pts.iter().enumerate() {
        let mut dists: Vec<(f32, usize)> = raw_pts
            .iter()
            .enumerate()
            .filter(|&(j, _)| j != i)
            .map(|(j, &(ox, oy, _, _))| ((ox - x).powi(2) + (oy - y).powi(2), j))
            .collect();
        dists.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));

        let mut ndx: Vec<f32> = dists.iter().take(k_nn).map(|&(_, j)| raw_pts[j].2).collect();
        let mut ndy: Vec<f32> = dists.iter().take(k_nn).map(|&(_, j)| raw_pts[j].3).collect();
        let med_x = fast_median(&mut ndx);
        let med_y = fast_median(&mut ndy);
        let vec_diff = (dx - med_x).hypot(dy - med_y);
        if vec_diff <= 1.75 {
            res_pts.push((x, y, dx, dy));
        }
    }

    if res_pts.len() < 10 {
        return None;
    }

    // Skip mesh if global homography already has sub-0.2px residuals everywhere
    let max_res = res_pts
        .iter()
        .map(|p| p.2.hypot(p.3))
        .fold(0.0f32, f32::max);
    if max_res < 0.20 {
        return None;
    }

    let w_f = width.max(1) as f32;
    let h_f = height.max(1) as f32;
    let diag = w_f.hypot(h_f);
    let sigma = diag * 0.14;
    let lambda = 0.08f32; // Gentle Tikhonov regularization toward 0 in star-free regions

    let mut mesh = LocalMesh {
        cols,
        rows,
        width: w_f,
        height: h_f,
        offsets: vec![(0.0, 0.0); cols * rows],
    };

    // Three boosting iterations: accurately fits smooth wide-angle radial curvature down to <0.2px
    for iter in 0..3 {
        let cur_sigma = sigma * 0.72f32.powi(iter);
        let cur_inv_2sig2 = 1.0 / (2.0 * cur_sigma * cur_sigma);
        let cur_lambda = lambda * (1.0 + 0.6 * iter as f32);

        let rem: Vec<(f32, f32, f32, f32)> = res_pts
            .iter()
            .map(|&(x, y, dx, dy)| {
                let (mx, my) = mesh.sample(x, y);
                (x, y, dx - mx, dy - my)
            })
            .collect();

        for gy in 0..rows {
            let ny = (gy as f32 / (rows - 1) as f32) * h_f;
            for gx in 0..cols {
                let nx = (gx as f32 / (cols - 1) as f32) * w_f;
                let mut sum_w = cur_lambda;
                let mut sum_dx = 0.0f32;
                let mut sum_dy = 0.0f32;
                for &(sx, sy, rdx, rdy) in &rem {
                    let d2 = (nx - sx) * (nx - sx) + (ny - sy) * (ny - sy);
                    let w = (-d2 * cur_inv_2sig2).exp();
                    if w > 1e-4 {
                        sum_w += w;
                        sum_dx += w * rdx;
                        sum_dy += w * rdy;
                    }
                }
                let idx = gy * cols + gx;
                mesh.offsets[idx].0 += sum_dx / sum_w;
                mesh.offsets[idx].1 += sum_dy / sum_w;
            }
        }
    }

    Some(mesh)
}

/// Triangle geometric-hash matching (scale & rotation invariant).
fn match_triangles(ref_stars: &[Star], src_stars: &[Star]) -> Vec<(usize, usize)> {
    let k_ref = ref_stars.len().min(45);
    let k_src = src_stars.len().min(45);
    if k_ref < 3 || k_src < 3 {
        return Vec::new();
    }

    let ref_tris = build_triangles(&ref_stars[..k_ref]);
    let src_tris = build_triangles(&src_stars[..k_src]);

    let mut votes: Vec<u32> = vec![0; k_ref * k_src];
    let tol = 0.014f32;

    // Sort src_tris by ratio1 for binary-search range pruning
    let mut src_sorted = src_tris;
    src_sorted.sort_unstable_by(|a, b| a.r1.total_cmp(&b.r1));

    for rt in &ref_tris {
        let low = rt.r1 - tol;
        let high = rt.r1 + tol;
        let start = src_sorted.partition_point(|t| t.r1 < low);
        for st in &src_sorted[start..] {
            if st.r1 > high {
                break;
            }
            if (st.r2 - rt.r2).abs() <= tol {
                // Check scale consistency within 10% (night sky timelapse focal length is fixed)
                let scale_ratio = rt.perimeter / st.perimeter.max(1e-4);
                if (0.90..=1.10).contains(&scale_ratio) {
                    for k in 0..3 {
                        votes[rt.verts[k] * k_src + st.verts[k]] += 1;
                    }
                }
            }
        }
    }

    // Extract top mutually-consistent voted pairs
    let mut scored: Vec<(u32, usize, usize)> = Vec::new();
    for ri in 0..k_ref {
        let mut best_si = 0;
        let mut best_v = 0u32;
        for si in 0..k_src {
            let v = votes[ri * k_src + si];
            if v > best_v {
                best_v = v;
                best_si = si;
            }
        }
        if best_v >= 2 {
            scored.push((best_v, ri, best_si));
        }
    }
    scored.sort_unstable_by_key(|a| std::cmp::Reverse(a.0));
    scored.into_iter().take(60).map(|(_, r, s)| (r, s)).collect()
}

struct TriDesc {
    /// Vertices ordered opposite to sides (d1 <= d2 <= d3) so matching vertex order is canonical.
    verts: [usize; 3],
    r1: f32,
    r2: f32,
    perimeter: f32,
}

fn build_triangles(stars: &[Star]) -> Vec<TriDesc> {
    let n = stars.len();
    let mut out = Vec::new();
    let k_nn = n.min(10);

    for i in 0..n {
        // Pick up to k_nn nearest neighbors to keep triangle count compact & local
        let mut dists: Vec<(f32, usize)> = (0..n)
            .filter(|&j| j != i)
            .map(|j| {
                let d2 = (stars[i].x - stars[j].x).powi(2) + (stars[i].y - stars[j].y).powi(2);
                (d2, j)
            })
            .collect();
        dists.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let neigh: Vec<usize> = dists.into_iter().take(k_nn).map(|(_, j)| j).collect();

        for a_idx in 0..neigh.len() {
            let j = neigh[a_idx];
            if j <= i {
                continue;
            }
            for &k in &neigh[(a_idx + 1)..] {
                if k <= j {
                    continue;
                }
                let d_ij = (stars[i].x - stars[j].x).hypot(stars[i].y - stars[j].y);
                let d_jk = (stars[j].x - stars[k].x).hypot(stars[j].y - stars[k].y);
                let d_ki = (stars[k].x - stars[i].x).hypot(stars[k].y - stars[i].y);

                // Sides opposite to vertices (k, i, j)
                let mut sides = [(d_jk, i), (d_ki, j), (d_ij, k)];
                sides.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
                let d1 = sides[0].0;
                let d2 = sides[1].0;
                let d3 = sides[2].0;
                if d3 < 12.0 || d1 < 4.0 {
                    continue;
                }
                // Reject near-collinear degenerate triangles
                if (d1 + d2) / d3 < 1.05 {
                    continue;
                }
                out.push(TriDesc {
                    verts: [sides[0].1, sides[1].1, sides[2].1],
                    r1: d1 / d3,
                    r2: d2 / d3,
                    perimeter: d1 + d2 + d3,
                });
            }
        }
    }
    out
}

/// Collect all one-to-one inlier pairs `(ref_idx, src_idx)` consistent with homography `h`.
fn collect_all_inliers(
    h: &Matrix3<f64>,
    ref_stars: &[Star],
    src_stars: &[Star],
    thresh_sq: f64,
) -> Vec<(usize, usize)> {
    pair_stars(ref_stars, src_stars, thresh_sq, |x, y| Some(apply_homography(h, x, y)))
}

/// Pair each reference star with the nearest free source star around its mapped position.
pub(crate) fn pair_stars(
    ref_stars: &[Star],
    src_stars: &[Star],
    thresh_sq: f64,
    map: impl Fn(f64, f64) -> Option<(f64, f64)>,
) -> Vec<(usize, usize)> {
    let mut inliers = Vec::new();
    let mut used_src = vec![false; src_stars.len()];

    for (ri, rs) in ref_stars.iter().enumerate() {
        let Some((px, py)) = map(rs.x as f64, rs.y as f64) else {
            continue;
        };
        let mut best_si = None;
        let mut best_d2 = thresh_sq;
        for (si, ss) in src_stars.iter().enumerate() {
            if used_src[si] {
                continue;
            }
            let dx = px - ss.x as f64;
            let dy = py - ss.y as f64;
            let d2 = dx * dx + dy * dy;
            if d2 < best_d2 {
                best_d2 = d2;
                best_si = Some(si);
            }
        }
        if let Some(si) = best_si {
            used_src[si] = true;
            inliers.push((ri, si));
        }
    }
    inliers
}

/// Exact 2-point similarity transform (translation + rotation + uniform scale) embedded in a 3x3 matrix.
fn fit_similarity_2pt(
    r0: (f64, f64),
    r1: (f64, f64),
    s0: (f64, f64),
    s1: (f64, f64),
) -> Option<Matrix3<f64>> {
    let drx = r1.0 - r0.0;
    let dry = r1.1 - r0.1;
    let denom = drx * drx + dry * dry;
    if denom < 25.0 {
        return None;
    }
    let dsx = s1.0 - s0.0;
    let dsy = s1.1 - s0.1;
    let scale_sq = (dsx * dsx + dsy * dsy) / denom;
    if !(0.85..=1.18).contains(&scale_sq) {
        return None;
    }
    let a = (drx * dsx + dry * dsy) / denom;
    let b = (drx * dsy - dry * dsx) / denom;
    let tx = s0.0 - (a * r0.0 - b * r0.1);
    let ty = s0.1 - (b * r0.0 + a * r0.1);
    Some(Matrix3::new(a, -b, tx, b, a, ty, 0.0, 0.0, 1.0))
}

/// Normalized Direct Linear Transform (Hartley DLT) for 3x3 projective homography.
/// Accumulates the 9x9 normal matrix A^T A on the stack (zero heap allocation, exact for n >= 4)
/// and extracts the unit eigenvector corresponding to the smallest eigenvalue.
type PointPair = ((f64, f64), (f64, f64));

fn fit_homography_dlt(pairs: &[PointPair]) -> Option<Matrix3<f64>> {
    let n = pairs.len();
    if n < 4 {
        return None;
    }

    let (t_ref, norm_ref) = normalize_points(pairs.iter().map(|p| p.0));
    let (t_src, norm_src) = normalize_points(pairs.iter().map(|p| p.1));

    let mut ata = SMatrix::<f64, 9, 9>::zeros();
    for i in 0..n {
        let (x, y) = norm_ref[i];
        let (u, v) = norm_src[i];
        let r0 = [-x, -y, -1.0, 0.0, 0.0, 0.0, u * x, u * y, u];
        let r1 = [0.0, 0.0, 0.0, -x, -y, -1.0, v * x, v * y, v];
        for r in 0..9 {
            let a0 = r0[r];
            let a1 = r1[r];
            for c in r..9 {
                ata[(r, c)] += a0 * r0[c] + a1 * r1[c];
            }
        }
    }
    // Mirror upper triangle to lower triangle
    for r in 0..9 {
        for c in 0..r {
            ata[(r, c)] = ata[(c, r)];
        }
    }

    let eig = ata.symmetric_eigen();
    let mut min_idx = 0usize;
    let mut min_val = f64::INFINITY;
    for i in 0..9 {
        if eig.eigenvalues[i] < min_val {
            min_val = eig.eigenvalues[i];
            min_idx = i;
        }
    }
    let hv = eig.eigenvectors.column(min_idx);
    let h_norm = Matrix3::new(
        hv[0], hv[1], hv[2], hv[3], hv[4], hv[5], hv[6], hv[7], hv[8],
    );
    let t_src_inv = t_src.try_inverse()?;
    let mut h = t_src_inv * h_norm * t_ref;
    if h[(2, 2)].abs() < 1e-12 {
        return None;
    }
    h /= h[(2, 2)];

    // Sanity check: determinant must be positive and near 1 (no degenerate flips/collapses)
    let det = h.determinant();
    if !det.is_finite() || det <= 0.2 || det >= 5.0 {
        return None;
    }
    Some(h)
}

fn normalize_points(pts: impl Iterator<Item = (f64, f64)>) -> (Matrix3<f64>, Vec<(f64, f64)>) {
    let pts: Vec<(f64, f64)> = pts.collect();
    let n = pts.len().max(1) as f64;
    let mx = pts.iter().map(|p| p.0).sum::<f64>() / n;
    let my = pts.iter().map(|p| p.1).sum::<f64>() / n;
    let avg_d = pts
        .iter()
        .map(|p| (p.0 - mx).hypot(p.1 - my))
        .sum::<f64>()
        / n;
    let s = if avg_d > 1e-9 {
        std::f64::consts::SQRT_2 / avg_d
    } else {
        1.0
    };
    let t = Matrix3::new(s, 0.0, -s * mx, 0.0, s, -s * my, 0.0, 0.0, 1.0);
    let norm = pts.into_iter().map(|(x, y)| (s * (x - mx), s * (y - my))).collect();
    (t, norm)
}

/// Tiny deterministic xorshift64 RNG (zero external dependency, reproducible RANSAC).
struct SimpleRng(u64);

impl SimpleRng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }
    #[inline]
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    #[inline]
    fn gen_range(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound.max(1)
    }
}

#[cfg(test)]
mod guided_tests {
    use super::*;

    #[test]
    fn lens_holds_table() {
        assert!(lens_holds(200, 150));
        assert!(lens_holds(180, 200), "a few stars less say nothing");
        assert!(!lens_holds(179, 200));
        assert!(!lens_holds(0, 0), "no star fits: nothing speaks for the lens");
        assert!(!lens_holds(5, 0));
    }

    /// `n` seeded stars spread evenly over a frame.
    fn random_stars(rng: &mut SimpleRng, n: usize, w: u32, h: u32) -> Vec<Star> {
        let mut unit = || (rng.next_u64() >> 40) as f32 / (1u64 << 24) as f32;
        (0..n)
            .map(|_| Star { x: unit() * w as f32, y: unit() * h as f32, flux: 1.0, peak: 1.0, snr: 20.0 })
            .collect()
    }

    /// Any four pairs fit a homography exactly, so a frame of other stars (gaps in clouds) must
    /// not count as aligned, however many stars there are.
    #[test]
    fn unrelated_stars_are_not_aligned() {
        let cfg = AlignConfig::default();
        let mut wrong = Vec::new();
        for (w, h) in [(960, 600), (1920, 1280), (6000, 4000)] {
            for (a, b) in [(8, 8), (20, 8), (50, 50), (200, 8), (200, 200), (400, 400)] {
                for seed in 1..=25u64 {
                    let mut rng = SimpleRng::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
                    let (p, q) = (random_stars(&mut rng, a, w, h), random_stars(&mut rng, b, w, h));
                    if let Ok(tf) = align_stars(&p, &q, w, h, &cfg) {
                        wrong.push((w, a, b, tf.inlier_count));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{} accepted (width, stars, stars, matches): {wrong:?}", wrong.len());
    }

    /// A satellite leaves a row of bright false stars that must not crowd out the real ones.
    #[test]
    fn a_trail_does_not_spoil_the_alignment() {
        let (w, h) = (1200, 800);
        for seed in 1..=25u64 {
            let mut rng = SimpleRng::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let sky = random_stars(&mut rng, 180, w, h);
            let mut with_trail: Vec<Star> = (0..200)
                .map(|i| Star { x: 180.0 + 4.2 * i as f32, y: 144.0 + 1.2 * i as f32, flux: 9.0, peak: 1.0, snr: 90.0 })
                .collect();
            with_trail.extend(&sky);
            let shifted: Vec<Star> = sky.iter().map(|s| Star { x: s.x + 9.0, y: s.y - 4.0, ..*s }).collect();
            for (reference, frame, dx, dy) in [(&with_trail, &shifted, 9.0, -4.0), (&shifted, &with_trail, -9.0, 4.0)] {
                let tf = align_stars(reference, frame, w, h, &AlignConfig::default())
                    .unwrap_or_else(|e| panic!("seed {seed}: {e}"));
                for (x, y) in [(300.0, 200.0), (900.0, 300.0), (600.0, 700.0)] {
                    let (mx, my) = tf.map_point(x, y);
                    assert!((mx - x - dx).hypot(my - y - dy) < 1.0, "seed {seed}: ({x}, {y}) -> ({mx}, {my})");
                }
            }
        }
    }

    /// A trail too short to be evident is left out once the first try fails.
    #[test]
    fn a_short_trail_is_left_out_on_the_second_try() {
        let (w, h) = (6000, 4000);
        let (mut retried, cfg) = (0, AlignConfig::default());
        for seed in 1..=25u64 {
            let mut rng = SimpleRng::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let sky = random_stars(&mut rng, 8, w, h);
            let mut with_trail: Vec<Star> =
                (0..18).map(|i| Star { x: 900.0 + 5.0 * i as f32, y: 700.0 + 2.0 * i as f32, ..sky[0] }).collect();
            with_trail.extend(&sky);
            assert!(!has_trail(with_trail.len(), without_trails(&with_trail).len(), w, h));
            let shifted: Vec<Star> = sky.iter().map(|s| Star { x: s.x + 9.0, y: s.y - 4.0, ..*s }).collect();
            retried += usize::from(align_all(&with_trail, &shifted, w, h, &cfg).is_err());
            let tf = align_stars(&with_trail, &shifted, w, h, &cfg).unwrap_or_else(|e| panic!("seed {seed}: {e}"));
            let (x, y) = tf.map_point(sky[0].x, sky[0].y);
            assert!((x - sky[0].x - 9.0).hypot(y - sky[0].y + 4.0) < 1.0, "seed {seed}");
        }
        assert!(retried > 0, "the second try was never needed");
    }

    #[test]
    fn unusable_stars_give_an_error() {
        let cfg = AlignConfig::default();
        let mut rng = SimpleRng::new(5);
        let good = random_stars(&mut rng, 50, 600, 400);
        let nan = vec![Star { x: f32::NAN, y: f32::NAN, ..good[0] }; 50];
        let same = vec![good[0]; 50];
        for bad in [&[][..], &good[..3], &nan, &same] {
            assert!(align_stars(&good, bad, 600, 400, &cfg).is_err());
            assert!(align_stars(bad, &good, 600, 400, &cfg).is_err());
        }
        for (w, h) in [(0, 0), (1, 1)] {
            assert!(align_stars(&good, &random_stars(&mut rng, 50, 600, 400), w, h, &cfg).is_err());
        }
    }

    /// The stars left between clouds are enough when they are the same stars.
    #[test]
    fn few_shared_stars_still_align() {
        let (w, h) = (6000, 4000);
        for (total, shared, extra) in [(8, 8, 0), (200, 14, 6), (400, 30, 10)] {
            for seed in 1..=25u64 {
                let mut rng = SimpleRng::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
                let p = random_stars(&mut rng, total, w, h);
                let mut q: Vec<Star> =
                    p[..shared].iter().map(|s| Star { x: s.x + 12.0, y: s.y - 5.0, ..*s }).collect();
                q.extend(random_stars(&mut rng, extra, w, h));
                let tf = align_stars(&p, &q, w, h, &AlignConfig::default())
                    .unwrap_or_else(|e| panic!("{total}/{shared}+{extra}, seed {seed}: {e}"));
                let (x, y) = tf.map_point(p[0].x, p[0].y);
                assert!((x - q[0].x).hypot(y - q[0].y) < 1.0, "{total}/{shared}, seed {seed}");
            }
        }
    }

    const W: f32 = 3000.0;
    const H: f32 = 2000.0;

    /// Seeded stars over an area much larger than the frame, about 300 per frame area.
    fn star_field(seed: u64) -> Vec<(f64, f64)> {
        let mut rng = SimpleRng::new(seed);
        let mut unit = move || (rng.next_u64() >> 40) as f64 / (1u64 << 24) as f64;
        (0..2700)
            .map(|_| ((unit() * 3.0 - 1.0) * W as f64, (unit() * 3.0 - 1.0) * H as f64))
            .collect()
    }

    /// Reference position to position in frame `k`: rotation about a pole above the frame.
    fn moved(p: (f64, f64), k: usize) -> (f64, f64) {
        let (pole_x, pole_y) = (1500.0, -3000.0);
        let (s, c) = (k as f64 * 0.25 / 60.0).sin_cos();
        let (dx, dy) = (p.0 - pole_x, p.1 - pole_y);
        (pole_x + c * dx - s * dy, pole_y + s * dx + c * dy)
    }

    fn visible(field: &[(f64, f64)], k: usize) -> Vec<Star> {
        let mut rng = SimpleRng::new(77 + k as u64);
        let mut noise = move || ((rng.next_u64() >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 0.4;
        let mut stars: Vec<Star> = field
            .iter()
            .enumerate()
            .map(|(i, &p)| (i, moved(p, k)))
            .filter(|(_, p)| p.0 >= 0.0 && p.1 >= 0.0 && p.0 < W as f64 && p.1 < H as f64)
            .map(|(i, p)| Star {
                x: p.0 as f32 + noise(),
                y: p.1 as f32 + noise(),
                // Twinkling reorders the stars, as in real frames.
                flux: (i % 97) as f32 / 97.0 + 2.0 * noise(),
                peak: 0.5,
                snr: 20.0,
            })
            .collect();
        stars.sort_by(|a, b| b.flux.total_cmp(&a.flux));
        stars
    }

    fn assert_follows(tf: &StarTransform, field: &[(f64, f64)], k: usize) {
        for &p in field {
            let q = moved(p, k);
            let inside = |a: (f64, f64)| {
                a.0 >= 0.0 && a.1 >= 0.0 && a.0 < W as f64 && a.1 < H as f64
            };
            if inside(p) && inside(q) {
                let (x, y) = tf.map_point(p.0 as f32, p.1 as f32);
                let err = (x as f64 - q.0).hypot(y as f64 - q.1);
                assert!(err < 1.0, "frame {k}: {err:.2} px off at {p:?}");
            }
        }
    }

    #[test]
    fn guided_aligner_follows_a_long_sequence() {
        let field = star_field(1);
        let reference = visible(&field, 0);
        let mut aligner =
            GuidedAligner::new(&reference, W as u32, H as u32, AlignConfig::default());
        let mut direct_failures = 0;
        for k in 1..=60 {
            let stars = visible(&field, k);
            let direct = align_stars(
                &reference,
                &stars,
                W as u32,
                H as u32,
                &AlignConfig::default(),
            );
            direct_failures += usize::from(direct.map_or(true, |tf| tf.inlier_count < 15));
            let tf = aligner.align(stars).unwrap();
            assert_follows(&tf, &field, k);
        }
        // Without the prediction this sequence cannot be followed.
        assert!(direct_failures > 0);
        aligner.restart();
        let tf = aligner.align(visible(&field, 1)).unwrap();
        assert_follows(&tf, &field, 1);
    }

    #[test]
    fn guided_aligner_rejects_a_wrong_match() {
        let field = star_field(2);
        let reference = visible(&field, 0);
        let mut aligner =
            GuidedAligner::new(&reference, W as u32, H as u32, AlignConfig::default());
        aligner.align(visible(&field, 1)).unwrap();
        for seed in 10..20 {
            assert!(aligner.align(visible(&star_field(seed), 0)).is_err());
        }
        let tf = aligner.align(visible(&field, 2)).unwrap();
        assert_follows(&tf, &field, 2);
    }

    #[test]
    fn guided_aligner_rejects_wrong_matches_of_few_stars() {
        // Four pairs always fit a homography exactly, so four matches prove nothing.
        for count in [6, 8, 10, 12, 20, 60, 90] {
            let few = |seed: u64, k: usize| {
                let mut stars = visible(&star_field(seed), k);
                stars.sort_by(|a, b| a.x.total_cmp(&b.x));
                let step = stars.len() / count;
                let picked = stars.into_iter().step_by(step.max(1)).take(count);
                picked.collect::<Vec<_>>()
            };
            let reference = few(30, 0);
            let mut aligner =
                GuidedAligner::new(&reference, W as u32, H as u32, AlignConfig::default());
            for seed in 31..61 {
                let result = aligner.align(few(seed, 0));
                assert!(result.is_err(), "{count} stars, seed {seed}: {result:?}");
            }
            // The same stars again, slightly shifted, still align.
            let mut shifted = reference.clone();
            shifted.iter_mut().for_each(|s| s.x += 6.0);
            let tf = aligner.align(shifted).unwrap();
            let (x, y) = tf.map_point(1500.0, 1000.0);
            assert!((x - 1506.0).hypot(y - 1000.0) < 1.0, "{count} stars: {x} {y}");
        }
    }

    #[test]
    fn guided_aligner_rejects_a_few_false_stars() {
        // Clouds: only noise is left to detect, next to a reference full of stars.
        let field = star_field(4);
        let reference = visible(&field, 0);
        let mut accepted = Vec::new();
        for count in 4..=9 {
            for seed in 100..130 {
                let mut aligner =
                    GuidedAligner::new(&reference, W as u32, H as u32, AlignConfig::default());
                aligner.align(visible(&field, 1)).unwrap();
                let mut noise = visible(&star_field(seed), 0);
                noise.truncate(count);
                if let Ok(tf) = aligner.align(noise) {
                    accepted.push((count, seed, tf.inlier_count));
                }
            }
        }
        assert!(accepted.is_empty(), "{} accepted: {accepted:?}", accepted.len());
    }

    #[test]
    fn guided_aligner_survives_a_gap() {
        let field = star_field(3);
        let reference = visible(&field, 0);
        let mut aligner =
            GuidedAligner::new(&reference, W as u32, H as u32, AlignConfig::default());
        for k in 1..=30 {
            aligner.align(visible(&field, k)).unwrap();
        }
        for _ in 0..5 {
            assert!(aligner.align(Vec::new()).is_err());
        }
        let tf = aligner.align(visible(&field, 36)).unwrap();
        assert_follows(&tf, &field, 36);
    }
}
