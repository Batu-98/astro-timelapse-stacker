use crate::calibration::fast_median;
use crate::error::{Result, TlError};
use crate::stars::Star;
use nalgebra::{Matrix3, SMatrix};
use serde::{Deserialize, Serialize};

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
}

impl StarTransform {
    pub fn identity() -> Self {
        Self {
            homography: Matrix3::identity(),
            local_mesh: None,
            inlier_count: 0,
            rms_error_px: 0.0,
        }
    }

    #[inline]
    pub fn map_point(&self, x: f32, y: f32) -> (f32, f32) {
        let (hx, hy) = apply_homography(&self.homography, x as f64, y as f64);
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

/// Estimate the backward transform from `ref_stars` to `src_stars`.
/// Uses geometric triangle-hash matching + spatial proximity RANSAC, refines a global
/// projective homography, and optionally fits a regularized wide-angle local distortion mesh.
pub fn align_stars(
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
                best_inliers = inliers;
            }
        }
    }

    // 4. Optional Wide-Angle Local Distortion Mesh
    // Gather wider-tolerance inliers so corners with 3-7px radial distortion are captured cleanly!
    let mesh_thresh_sq = (cfg.mesh_inlier_px.max(cfg.ransac_inlier_px) as f64).powi(2);
    let mesh_pairs = collect_all_inliers(&best_h, ref_stars, src_stars, mesh_thresh_sq);

    let local_mesh = if cfg.enable_local_mesh && mesh_pairs.len() >= 12 {
        fit_local_mesh(
            &best_h,
            ref_stars,
            src_stars,
            &mesh_pairs,
            width,
            height,
            cfg.mesh_cols.max(4),
            cfg.mesh_rows.max(4),
        )
    } else {
        None
    };

    let transform = StarTransform {
        homography: best_h,
        local_mesh,
        inlier_count: best_inliers.len(),
        rms_error_px: 0.0,
    };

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

    Ok(StarTransform {
        inlier_count: final_count,
        rms_error_px: rms,
        ..transform
    })
}

/// Fit a regularized, smooth 2D displacement grid using iterative Gaussian RBF boosting
/// on the post-homography star residuals, with spatial-neighbor vector consistency filtering
/// so false star matches can never distort the wide-angle lens mesh.
#[allow(clippy::too_many_arguments)]
fn fit_local_mesh(
    h: &Matrix3<f64>,
    ref_stars: &[Star],
    src_stars: &[Star],
    pairs: &[(usize, usize)],
    width: u32,
    height: u32,
    cols: usize,
    rows: usize,
) -> Option<LocalMesh> {
    // Compute raw residual vectors (src - H(ref))
    let mut raw_pts: Vec<(f32, f32, f32, f32)> = Vec::with_capacity(pairs.len());
    for &(ri, si) in pairs {
        let rx = ref_stars[ri].x;
        let ry = ref_stars[ri].y;
        let (hx, hy) = apply_homography(h, rx as f64, ry as f64);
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
    let mut inliers = Vec::new();
    let mut used_src = vec![false; src_stars.len()];

    for (ri, rs) in ref_stars.iter().enumerate() {
        let (px, py) = apply_homography(h, rs.x as f64, rs.y as f64);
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
