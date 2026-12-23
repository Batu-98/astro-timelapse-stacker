//! Real-data plate-solve acceptance (all `#[ignore]`).
//!
//! Needs `TLSTACK_STAR_CATALOG` pointing at a catalog component and the local RAW sequences;
//! each test prints a skip message and returns when its data is absent.
//!
//! ```text
//! TLSTACK_STAR_CATALOG=<catalog dir> cargo test --release -p tlstack-core --test plate_solve_real -- --ignored --nocapture
//! ```

use std::path::{Path, PathBuf};

use tlstack_core::catalog::{StarCatalog, CATALOG_ENV};
use tlstack_core::demosaic::demosaic_bayer;
use tlstack_core::exif::{read_frame_meta, resolve_optics, OpticsOverride};
use tlstack_core::image_buf::{DecodedFrame, LinearImage};
use tlstack_core::io::{decode_frame, discover_frames_in_dir, InputColorSpace};
use tlstack_core::platesolve::{
    detect_for_solve, focal_px, solve, FocalSweep, PlateSolution, SolveFailure, SolveInput,
    SolveOptions,
};

fn catalog() -> Option<StarCatalog> {
    let Ok(dir) = std::env::var(CATALOG_ENV) else {
        eprintln!("skipping: {CATALOG_ENV} not set");
        return None;
    };
    Some(StarCatalog::open(Path::new(&dir), true).expect("catalog opens"))
}

fn repo_tests_dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tests")
        .join(name)
}

fn load_linear(path: &Path) -> LinearImage {
    match decode_frame(path, InputColorSpace::default()).expect("frame decodes") {
        DecodedFrame::Bayer(bayer) => demosaic_bayer(&bayer),
        DecodedFrame::LinearRgb(img) => img,
    }
}

/// Solve one frame with the focal length from EXIF/manual optics.
fn solve_frame(
    path: &Path,
    catalog: &StarCatalog,
    manual: &OpticsOverride,
    sweep: FocalSweep,
) -> Result<PlateSolution, SolveFailure> {
    let img = load_linear(path);
    let meta = read_frame_meta(path).expect("metadata reads");
    let optics = resolve_optics(&meta, manual, img.width, img.height);
    let stars = detect_for_solve(&img, None);
    let pitch = optics
        .map(|o| o.pixel_pitch_um as f64)
        .or(manual.pixel_pitch_um.map(f64::from));
    let focal = optics.map(|o| focal_px(o.focal_length_mm as f64, o.pixel_pitch_um as f64));
    eprintln!(
        "{}: {}x{}, {} stars, focal {:?} px, pitch {:?} um",
        path.display(),
        img.width,
        img.height,
        stars.len(),
        focal,
        pitch
    );
    let input = SolveInput {
        stars: &stars,
        width: img.width,
        height: img.height,
        mask: None,
        focal_px: focal,
        pitch_um: pitch,
        epoch: None,
    };
    let opts = SolveOptions {
        focal_sweep: sweep,
        ..SolveOptions::default()
    };
    let result = solve(&input, catalog, &opts);
    eprintln!("{result:#?}");
    result
}

#[test]
#[ignore = "needs TLSTACK_STAR_CATALOG and tests/TL01"]
fn tl01_reference_solves() {
    let Some(catalog) = catalog() else { return };
    let dir = repo_tests_dir("TL01");
    let Ok(frames) = discover_frames_in_dir(&dir) else {
        eprintln!("skipping: {} not found", dir.display());
        return;
    };
    assert!(!frames.is_empty(), "no frames in {}", dir.display());
    let middle = &frames[frames.len() / 2];
    let sol = solve_frame(middle, &catalog, &OpticsOverride::default(), FocalSweep::Auto)
        .expect("TL01 middle frame solves");
    assert!(sol.residual_p95_px < 2.0, "P95 {}", sol.residual_p95_px);
    assert!(sol.elapsed_ms < 10_000, "took {} ms", sol.elapsed_ms);
}

/// Prints the residuals of the TL01 solution binned by image row and by radius, to tell lens
/// distortion (grows with radius) from atmospheric refraction (grows toward the horizon).
#[test]
#[ignore = "diagnostic; needs TLSTACK_STAR_CATALOG and tests/TL01"]
fn tl01_residual_map() {
    use nalgebra::Vector3;
    use tlstack_core::platesolve::SolveCamera;
    let Some(catalog) = catalog() else { return };
    // TLSTACK_RESIDUAL_FRAME picks another frame; default is the TL01 middle frame.
    let middle = match std::env::var("TLSTACK_RESIDUAL_FRAME") {
        Ok(p) => PathBuf::from(p),
        Err(_) => {
            let Ok(frames) = discover_frames_in_dir(&repo_tests_dir("TL01")) else { return };
            frames[frames.len() / 2].clone()
        }
    };
    let middle = &middle;
    let sol = solve_frame(middle, &catalog, &OpticsOverride::default(), FocalSweep::Auto)
        .expect("solves");
    let img = load_linear(middle);
    let stars = detect_for_solve(&img, None);
    let cam = SolveCamera { width: img.width, height: img.height, focal_px: sol.focal_px, k1: sol.k1, pp_shift: sol.pp_shift_px };
    let r = sol.rotation_matrix();
    let (cx, cy) = cam.principal_point();
    let half_diag = (img.width as f64).hypot(img.height as f64) / 2.0;
    let mut pairs: Vec<(f64, f64, [f64; 3])> = Vec::new();
    let mut rows = [(0.0f64, 0.0f64, 0.0f64, 0usize); 8];
    let mut rings = [(0.0f64, 0.0f64, 0usize); 6];
    // 4x4 grid: sum dx, sum dy, sum radial, sum tangential, count.
    let mut grid = [[(0.0f64, 0.0f64, 0.0f64, 0.0f64, 0usize); 4]; 4];
    for s in stars.iter().take(400) {
        let (x, y) = (s.x as f64, s.y as f64);
        let sky = r * Vector3::from(cam.ray(x, y));
        let tol = 4.0 / cam.focal_px;
        let found = catalog.cone([sky.x, sky.y, sky.z], tol, Some(1));
        let Some(&j) = found.first() else { continue };
        let q = r.transpose() * Vector3::from(catalog.vector(j, None));
        let Some((px, py)) = cam.project([q.x, q.y, q.z]) else { continue };
        let (dx, dy) = (x - px, y - py);
        pairs.push((x, y, [q.x, q.y, q.z]));
        let row = ((y / img.height as f64) * 8.0).min(7.0) as usize;
        rows[row].0 += dx;
        rows[row].1 += dy;
        rows[row].2 += dx * dx + dy * dy;
        rows[row].3 += 1;
        let rad = (x - cx).hypot(y - cy) / half_diag;
        let ring = (rad * 6.0).min(5.0) as usize;
        let radial = ((x - cx) * dx + (y - cy) * dy) / (x - cx).hypot(y - cy).max(1.0);
        rings[ring].0 += radial;
        rings[ring].1 += dx * dx + dy * dy;
        rings[ring].2 += 1;
        let (gx, gy) = (
            ((x / img.width as f64) * 4.0).min(3.0) as usize,
            ((y / img.height as f64) * 4.0).min(3.0) as usize,
        );
        let rn = (x - cx).hypot(y - cy).max(1.0);
        let tangential = (-(y - cy) * dx + (x - cx) * dy) / rn;
        let g = &mut grid[gy][gx];
        g.0 += dx;
        g.1 += dy;
        g.2 += radial;
        g.3 += tangential;
        g.4 += 1;
    }
    lens_model_experiment(&pairs, &cam);
    for (gy, row) in grid.iter().enumerate() {
        let line: Vec<String> = row
            .iter()
            .map(|(sx, sy, sr, st, n)| {
                let n = (*n).max(1) as f64;
                format!("({:+.1},{:+.1} r{:+.1} t{:+.1})", sx / n, sy / n, sr / n, st / n)
            })
            .collect();
        eprintln!("grid {gy}: {}", line.join(" "));
    }
    for (i, (sx, sy, ss, n)) in rows.iter().enumerate() {
        if *n > 0 {
            let n = *n as f64;
            eprintln!("row {i}: n {n:>3} mean dx {:+.2} dy {:+.2} rms {:.2}", sx / n, sy / n, (ss / n).sqrt());
        }
    }
    for (i, (sr, ss, n)) in rings.iter().enumerate() {
        if *n > 0 {
            let n = *n as f64;
            eprintln!("ring {i}: n {n:>3} mean radial {:+.2} rms {:.2}", sr / n, (ss / n).sqrt());
        }
    }
}

/// Stack TL01 with 5-frame windows and plate-solve every window: blind on the first, hinted on
/// the rest. Prints per-window numbers and the medians.
#[test]
#[ignore = "needs TLSTACK_STAR_CATALOG and tests/TL01"]
fn tl01_stacked_windows_solve() {
    use std::sync::Arc;
    use std::time::Duration;
    use tlstack_core::compute::{ComputeMode, ComputeSettings};
    use tlstack_core::pipeline::{process_sequence, EdgeHandling, PlateSolveConfig, StackConfig};
    let Some(catalog) = catalog() else { return };
    let dir = repo_tests_dir("TL01");
    let Ok(frames) = discover_frames_in_dir(&dir) else { return };
    let out = std::env::temp_dir().join(format!("tlstack_tl01_solve_{}", std::process::id()));
    let cfg = StackConfig {
        window_size: 5,
        stride: 1,
        edge_handling: EdgeHandling::FullWindowsOnly,
        output_format: tlstack_core::io::OutputFormat::Jpeg8,
        compute: ComputeSettings { compute_mode: ComputeMode::Cpu, ..Default::default() },
        plate_solve: Some(PlateSolveConfig {
            catalog: Arc::new(catalog),
            optics: OpticsOverride::default(),
            budget: Duration::from_secs(10),
            every_window: true,
        }),
        ..StackConfig::default()
    };
    let report = process_sequence(&frames, &out, None, &[], &[], &cfg, None, |_| {}).expect("runs");
    let _ = std::fs::remove_dir_all(&out);
    let mut p95 = Vec::new();
    let mut fit = Vec::new();
    let mut hinted_ms = Vec::new();
    for ws in &report.plate_solutions {
        match &ws.result {
            Ok(s) => {
                eprintln!(
                    "window {:>2} {}: hinted {} matched {} fit {:.2} p95 {:.2} focal {:.0} k1 {:+.3} {} ms",
                    ws.output_index, ws.center_frame, s.hinted, s.matched, s.fit_px,
                    s.residual_p95_px, s.focal_px, s.k1, s.elapsed_ms
                );
                p95.push(s.residual_p95_px);
                fit.push(s.fit_px);
                if s.hinted {
                    hinted_ms.push(s.elapsed_ms as f64);
                }
            }
            Err(f) => eprintln!("window {:>2} {}: FAILED {}", ws.output_index, ws.center_frame, f.reason),
        }
    }
    let median = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v.get(v.len() / 2).copied().unwrap_or(f64::NAN)
    };
    eprintln!(
        "solved {}/{} | median fit {:.2} | median P95 {:.2} | median hinted {:.0} ms | plate_solve_secs {:.2}",
        p95.len(), report.plate_solutions.len(), median(&mut fit), median(&mut p95),
        median(&mut hinted_ms), report.stage_timings.plate_solve_secs
    );
    assert_eq!(p95.len(), report.plate_solutions.len(), "every window solves");
    assert!(median(&mut p95) < 2.0, "median P95 {}", median(&mut p95));
}

/// Diagnostic: refit small rotation, focal, k1 (and optionally a principal-point shift) to the
/// matched pairs by Gauss-Newton with a numeric Jacobian; prints RMS and P95 for both models.
fn lens_model_experiment(
    pairs: &[(f64, f64, [f64; 3])],
    cam: &tlstack_core::platesolve::SolveCamera,
) {
    use nalgebra::{DMatrix, DVector, Rotation3, Vector3};
    let residuals = |p: &[f64; 8]| -> Option<Vec<f64>> {
        let rot = Rotation3::new(Vector3::new(p[0], p[1], p[2]));
        let c = tlstack_core::platesolve::SolveCamera { focal_px: p[3], k1: p[4], ..*cam };
        let mut out = Vec::with_capacity(pairs.len() * 2);
        for (x, y, q) in pairs {
            let v = rot * Vector3::from(*q);
            let (px, py) = c.project([v.x, v.y, v.z])?;
            // Extra r^4 term about the (shifted) principal point: approximates k2.
            let (cx0, cy0) = c.principal_point();
            let (ex, ey) = (px - cx0, py - cy0);
            let r4 = ((ex * ex + ey * ey) / (p[3] * p[3])).powi(2);
            let s = 1.0 + p[7] * r4;
            out.push(x - (cx0 + ex * s + p[5]));
            out.push(y - (cy0 + ey * s + p[6]));
        }
        Some(out)
    };
    let stats = |r: &[f64]| {
        let mut d: Vec<f64> = r.chunks(2).map(|c| c[0].hypot(c[1])).collect();
        let rms = (d.iter().map(|v| v * v).sum::<f64>() / d.len() as f64).sqrt();
        d.sort_by(f64::total_cmp);
        (rms, d[((d.len() as f64 * 0.95) as usize).min(d.len() - 1)])
    };
    for (free_pp, free_k2) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut p = [0.0, 0.0, 0.0, cam.focal_px, cam.k1, 0.0, 0.0, 0.0];
        let idx: Vec<usize> = (0..5)
            .chain(if free_pp { vec![5, 6] } else { vec![] })
            .chain(if free_k2 { vec![7] } else { vec![] })
            .collect();
        let n_free = idx.len();
        for _ in 0..15 {
            let Some(r0) = residuals(&p) else { break };
            let mut j = DMatrix::<f64>::zeros(r0.len(), n_free);
            for (col, &k) in idx.iter().enumerate() {
                let h = match k { 3 => 1e-3 * p[3], 5 | 6 => 0.1, 7 => 1e-4, _ => 1e-6 };
                let mut q = p;
                q[k] += h;
                let Some(r1) = residuals(&q) else { return };
                for i in 0..r0.len() {
                    j[(i, col)] = (r1[i] - r0[i]) / h;
                }
            }
            let r = DVector::from_vec(r0);
            let Some(step) = (j.transpose() * &j).lu().solve(&(j.transpose() * &r)) else { break };
            for (col, &k) in idx.iter().enumerate() {
                p[k] -= step[col];
            }
        }
        if let Some(r) = residuals(&p) {
            let (rms, p95) = stats(&r);
            eprintln!(
                "model pp={free_pp:<5} k2={free_k2:<5}: n {} rms {rms:.2} p95 {p95:.2} focal {:.1} k1 {:+.4} k2 {:+.4} pp ({:+.1}, {:+.1})",
                pairs.len(), p[3], p[4], p[7], p[5], p[6]
            );
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Real-data acceptance on the maintainer's sequences (spec §6). Each test skips with a message
// when its folder is absent. Run them one at a time so the timings are not shared:
//
//   TLSTACK_STAR_CATALOG=<catalog dir> cargo test --release -p tlstack-core --test plate_solve_real \
//       -- --ignored --nocapture --test-threads=1
// ---------------------------------------------------------------------------------------------

const Z6_KARTAL: &str = r"C:\Astro\2026-08-12_Denizli\z6_kartal";
const Z6_TOPUKLU: &str = r"C:\Astro\2026-08-12_Denizli\Z6_topuklu";
const CANON_6D: &str = r"C:\Astro\2026-11-08_Gonen\D6-raw";
/// Z6_topuklu starts with 10 frames at 50 mm (test shots, 15-90 s, minutes apart); the timelapse
/// itself is at 24 mm from this index on.
const TOPUKLU_50MM_FRAMES: usize = 10;
/// z6_kartal starts with 5 setup frames (ISO 6400, minutes apart, each at a different pointing:
/// they solve one by one, but windows mixing them do not stack); the timelapse (10 s cadence)
/// starts at this index.
const KARTAL_SETUP_FRAMES: usize = 5;
const WINDOW: usize = 5;
const CONSECUTIVE_WINDOWS: usize = 20;

fn frames_of(dir: &str) -> Option<Vec<PathBuf>> {
    match discover_frames_in_dir(Path::new(dir)) {
        Ok(f) if !f.is_empty() => Some(f),
        _ => {
            eprintln!("skipping: {dir} not found or empty");
            None
        }
    }
}

/// Stack `frames` with `WINDOW`-frame windows (stride 1, CPU, small JPEGs to a temp folder) and plate-solve
/// every window: blind on the first, hinted on the rest.
fn stack_and_solve(
    frames: &[PathBuf],
    catalog: &std::sync::Arc<StarCatalog>,
    optics: OpticsOverride,
) -> Vec<tlstack_core::pipeline::WindowSolve> {
    use std::time::Duration;
    use tlstack_core::compute::{ComputeMode, ComputeSettings};
    use tlstack_core::pipeline::{process_sequence, EdgeHandling, PlateSolveConfig, StackConfig};
    // The tests run in parallel in one process, so every call needs its own folder.
    static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let out = std::env::temp_dir().join(format!("tlstack_real_solve_{}_{call}", std::process::id()));
    let cfg = StackConfig {
        window_size: WINDOW,
        stride: 1,
        edge_handling: EdgeHandling::FullWindowsOnly,
        output_format: tlstack_core::io::OutputFormat::Jpeg8,
        compute: ComputeSettings { compute_mode: ComputeMode::Cpu, ..Default::default() },
        plate_solve: Some(PlateSolveConfig {
            catalog: std::sync::Arc::clone(catalog),
            optics,
            budget: Duration::from_secs(10),
            every_window: true,
        }),
        ..StackConfig::default()
    };
    let report = process_sequence(frames, &out, None, &[], &[], &cfg, None, |_| {}).expect("runs");
    let _ = std::fs::remove_dir_all(&out);
    report.plate_solutions
}

fn print_window(ws: &tlstack_core::pipeline::WindowSolve) {
    match &ws.result {
        Ok(s) => eprintln!(
            "window {:>2} {}: hinted {:<5} matched {:>3} fit {:.2} p95 {:.2} focal {:.0} k1 {:+.3} pp ({:+.0}, {:+.0}) {} ms",
            ws.output_index, ws.center_frame, s.hinted, s.matched, s.fit_px, s.residual_p95_px,
            s.focal_px, s.k1, s.pp_shift_px.0, s.pp_shift_px.1, s.elapsed_ms
        ),
        Err(f) => eprintln!("window {:>2} {}: FAILED {}", ws.output_index, ws.center_frame, f.reason),
    }
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(f64::NAN)
}

/// Window 0 blind and the following windows hinted: all solve, P95 < 2 px, blind < 10 s,
/// hinted < 1 s each.
fn check_sequence(name: &str, frames: &[PathBuf], optics: OpticsOverride) {
    let Some(catalog) = catalog() else { return };
    let catalog = std::sync::Arc::new(catalog);
    let n = (WINDOW - 1 + CONSECUTIVE_WINDOWS).min(frames.len());
    let windows = stack_and_solve(&frames[..n], &catalog, optics);
    windows.iter().for_each(print_window);
    let solved: Vec<&PlateSolution> = windows.iter().filter_map(|w| w.result.as_ref().ok()).collect();
    eprintln!(
        "{name}: solved {}/{} | median P95 {:.2} | median fit {:.2} | median hinted {:.0} ms",
        solved.len(),
        windows.len(),
        median(solved.iter().map(|s| s.residual_p95_px).collect()),
        median(solved.iter().map(|s| s.fit_px).collect()),
        median(solved.iter().filter(|s| s.hinted).map(|s| s.elapsed_ms as f64).collect()),
    );
    assert_eq!(windows.len(), n + 1 - WINDOW);
    assert_eq!(solved.len(), windows.len(), "{name}: every window solves");
    let first = solved[0];
    assert!(!first.hinted && first.elapsed_ms < 10_000, "{name}: blind took {} ms", first.elapsed_ms);
    for s in &solved {
        assert!(s.residual_p95_px < 2.0, "{name}: P95 {}", s.residual_p95_px);
        if s.hinted {
            assert!(s.elapsed_ms < 1_000, "{name}: hinted took {} ms", s.elapsed_ms);
        }
    }
}

#[test]
#[ignore = "needs TLSTACK_STAR_CATALOG and the Z6 kartal sequence"]
fn z6_kartal_solves() {
    let Some(frames) = frames_of(Z6_KARTAL) else { return };
    check_sequence("z6_kartal", &frames[KARTAL_SETUP_FRAMES..], OpticsOverride::default());
}

#[test]
#[ignore = "needs TLSTACK_STAR_CATALOG and the Z6 topuklu sequence"]
fn z6_topuklu_solves() {
    let Some(frames) = frames_of(Z6_TOPUKLU) else { return };
    check_sequence("z6_topuklu", &frames[TOPUKLU_50MM_FRAMES..], OpticsOverride::default());
}

/// Longest untracked exposure whose stars are still points at 50 mm for the P95 check
/// (the sky moves about 15″/s, 0.6 px/s at 24.5″/px).
const POINT_STAR_MAX_EXPOSURE_S: f32 = 20.0;

/// The 50 mm narrow end: the ten 50 mm frames of Z6_topuklu, each solved blind on its own.
/// Frames up to `POINT_STAR_MAX_EXPOSURE_S` must solve with P95 < 2 px. The 60-90 s frames
/// (untracked, trails of 35-55 px, so no point-like centroids) are tried and reported only.
#[test]
#[ignore = "needs TLSTACK_STAR_CATALOG and the Z6 topuklu sequence"]
fn z6_topuklu_50mm_frames_solve() {
    let Some(catalog) = catalog() else { return };
    let Some(frames) = frames_of(Z6_TOPUKLU) else { return };
    for path in &frames[..TOPUKLU_50MM_FRAMES] {
        let exposure = read_frame_meta(path).ok().and_then(|m| m.exposure_time_s).unwrap_or(f32::NAN);
        let point_stars = exposure <= POINT_STAR_MAX_EXPOSURE_S;
        let sol = match solve_frame(path, &catalog, &OpticsOverride::default(), FocalSweep::Auto) {
            Ok(sol) => sol,
            Err(f) if !point_stars => {
                eprintln!("{} ({exposure} s): not solved ({}), trailed frame", path.display(), f.reason);
                continue;
            }
            Err(f) => panic!("{} not solved: {}", path.display(), f.reason),
        };
        eprintln!(
            "{} ({exposure} s): focal {:.0} k1 {:+.3} p95 {:.2} {} ms",
            path.display(), sol.focal_px, sol.k1, sol.residual_p95_px, sol.elapsed_ms
        );
        if point_stars {
            assert!(sol.residual_p95_px < 2.0, "P95 {}", sol.residual_p95_px);
            assert!(sol.elapsed_ms < 10_000, "took {} ms", sol.elapsed_ms);
        }
    }
}

fn canon_6d_window0(optics: OpticsOverride) -> Option<PlateSolution> {
    let catalog = std::sync::Arc::new(catalog()?);
    let frames = frames_of(CANON_6D)?;
    let windows = stack_and_solve(&frames[..WINDOW], &catalog, optics);
    windows.iter().for_each(print_window);
    let sol = windows[0].result.clone().expect("Canon 6D window 0 solves");
    assert!(sol.residual_p95_px < 2.0, "P95 {}", sol.residual_p95_px);
    assert!(sol.elapsed_ms < 10_000, "took {} ms", sol.elapsed_ms);
    Some(sol)
}

#[test]
#[ignore = "needs TLSTACK_STAR_CATALOG and the Canon 6D sequence"]
fn canon_6d_solves_with_manual_focal() {
    let optics = OpticsOverride { focal_length_mm: Some(35.0), pixel_pitch_um: None };
    canon_6d_window0(optics);
}

/// No focal length anywhere: the sweep must land on the focal length that the manual-focal solve
/// refits to (the lens is 35 mm nominal; both measure about 36.4 mm, see spec §8).
#[test]
#[ignore = "needs TLSTACK_STAR_CATALOG and the Canon 6D sequence"]
fn canon_6d_solves_by_sweep() {
    let Some(sweep) = canon_6d_window0(OpticsOverride::default()) else { return };
    let manual = canon_6d_window0(OpticsOverride { focal_length_mm: Some(35.0), pixel_pitch_um: None })
        .expect("manual-focal solve");
    let rel = (sweep.focal_px - manual.focal_px).abs() / manual.focal_px;
    eprintln!("sweep focal {:.1} px, manual {:.1} px, diff {:.3} %", sweep.focal_px, manual.focal_px, rel * 100.0);
    assert!(rel < 0.01, "sweep focal {} vs manual {}", sweep.focal_px, manual.focal_px);
}

/// Median over the five blind solves (TL01, Z6 kartal, Z6 topuklu 24 mm, Canon 6D manual and
/// sweep) of window 0 < 3 s.
#[test]
#[ignore = "needs TLSTACK_STAR_CATALOG and all real sequences"]
fn median_blind_solve_under_3s() {
    let Some(catalog) = catalog() else { return };
    let catalog = std::sync::Arc::new(catalog);
    let manual_35 = OpticsOverride { focal_length_mm: Some(35.0), pixel_pitch_um: None };
    let cases: [(&str, String, usize, OpticsOverride); 5] = [
        ("TL01", repo_tests_dir("TL01").display().to_string(), 0, OpticsOverride::default()),
        ("z6_kartal", Z6_KARTAL.to_string(), KARTAL_SETUP_FRAMES, OpticsOverride::default()),
        ("z6_topuklu", Z6_TOPUKLU.to_string(), TOPUKLU_50MM_FRAMES, OpticsOverride::default()),
        ("6d_manual", CANON_6D.to_string(), 0, manual_35),
        ("6d_sweep", CANON_6D.to_string(), 0, OpticsOverride::default()),
    ];
    let mut times = Vec::new();
    for (name, dir, start, optics) in cases {
        let Some(frames) = frames_of(&dir) else { return };
        let windows = stack_and_solve(&frames[start..start + WINDOW], &catalog, optics);
        let sol = windows[0].result.as_ref().unwrap_or_else(|f| panic!("{name}: {}", f.reason));
        eprintln!("{name}: blind {} ms, {} tried", sol.elapsed_ms, sol.tried);
        times.push(sol.elapsed_ms as f64);
    }
    let m = median(times);
    eprintln!("median blind solve {m:.0} ms");
    assert!(m < 3_000.0, "median blind {m} ms");
}

/// No false solves against the real catalog (spec §6): random star fields with realistic
/// brightness spread, at 14/24/35/50 mm on a 6048x4024 Z6-sized frame, blind with the focal
/// sweep (the widest search) and the full 10 s budget. `TLSTACK_FP_FIELDS` overrides the count
/// (default 1,000). Fields run in parallel; the budget per field is unchanged.
#[test]
#[ignore = "slow; needs TLSTACK_STAR_CATALOG"]
fn real_catalog_random_fields_never_accepted() {
    use rayon::prelude::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tlstack_core::platesolve::synthetic::random_field;
    let Some(catalog) = catalog() else { return };
    let fields: usize = std::env::var("TLSTACK_FP_FIELDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1_000);
    let (w, h) = (6048u32, 4024u32);
    let accepted = AtomicUsize::new(0);
    let started = std::time::Instant::now();
    let tried: usize = (0..fields)
        .into_par_iter()
        .map(|i| {
            let focal_mm = [14.0, 24.0, 35.0, 50.0][i % 4];
            let count = 150 + (i * 37) % 850;
            let stars = random_field(w, h, count, 0x5eed_0000 + i as u64);
            let input = SolveInput {
                stars: &stars,
                width: w,
                height: h,
                mask: None,
                focal_px: Some(focal_px(focal_mm, 5.94)),
                pitch_um: Some(5.94),
                epoch: None,
            };
            match solve(&input, &catalog, &SolveOptions::default()) {
                Ok(sol) => {
                    accepted.fetch_add(1, Ordering::Relaxed);
                    eprintln!(
                        "FALSE SOLVE field {i} ({focal_mm} mm, {count} stars): matched {} log-odds {:.1}",
                        sol.matched, sol.log_odds
                    );
                    sol.tried
                }
                Err(f) => f.tried,
            }
        })
        .sum();
    let n = accepted.load(Ordering::Relaxed);
    eprintln!(
        "{fields} random fields: {n} accepted, {tried} candidates verified, {:.0} s",
        started.elapsed().as_secs_f64()
    );
    assert_eq!(n, 0, "{n} false solves");
}

/// Photometric star colour on real frames: a tint added to the frame is found again exactly, and
/// a proxy gets the same gains as the full-size frame.
/// `TLSTACK_COLOR_FRAMES` (`;`-separated) picks frames; the default is one TL01 frame.
#[test]
#[ignore = "needs TLSTACK_STAR_CATALOG and tests/TL01"]
fn photometric_star_color_finds_a_known_tint() {
    use tlstack_core::{
        apply_astro_with_refs, downsample_proxy, AstroConfig, AstroState, StarColorMode, StarColorRefs,
    };
    let Some(catalog) = catalog() else { return };
    let frames: Vec<PathBuf> = match std::env::var("TLSTACK_COLOR_FRAMES") {
        Ok(v) => v.split(';').map(PathBuf::from).collect(),
        Err(_) => vec![repo_tests_dir("TL01").join("DSC_0009.NEF")],
    };
    let cfg = AstroConfig {
        color_calibration_enabled: true,
        star_color_mode: StarColorMode::Photometric,
        ..Default::default()
    };
    for path in frames.iter().filter(|p| p.is_file()) {
        let sol = solve_frame(path, &catalog, &OpticsOverride::default(), FocalSweep::Auto).expect("solves");
        let full = load_linear(path);
        let refs = StarColorRefs::new(&sol, &catalog, full.width, full.height);
        // Returns the cast [ln R/G, ln B/G] that the gains remove.
        let cast = |img: &LinearImage| {
            let mut state = AstroState::default();
            apply_astro_with_refs(&mut img.clone(), None, &cfg, &mut state, Some(&refs));
            let r = state.star_color().unwrap();
            assert_eq!(r.method, Some(StarColorMode::Photometric));
            let c = [-(r.gain[0] / r.gain[1]).ln(), -(r.gain[2] / r.gain[1]).ln()];
            eprintln!("{} px: {} stars, cast R/G {:+.3} B/G {:+.3}", img.width, r.stars, c[0], c[1]);
            c
        };
        let plain = cast(&full);
        let proxy = cast(&downsample_proxy(&full, 1600));
        let mut tinted = full.clone();
        for px in tinted.data.chunks_mut(3) {
            px[0] = (px[0] as f32 * 0.85) as u16;
            px[2] = (px[2] as f32 * 0.7) as u16;
        }
        let tinted = cast(&tinted);
        for (c, tint) in [0.85f32, 0.7].into_iter().enumerate() {
            let found = tinted[c] - plain[c];
            assert!((found - tint.ln()).abs() < 0.03, "channel {c}: tint {found} vs {}", tint.ln());
            assert!((proxy[c] - plain[c]).abs() < 0.08, "channel {c}: proxy {} vs {}", proxy[c], plain[c]);
        }
    }
}
