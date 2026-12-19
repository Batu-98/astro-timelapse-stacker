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
    let dir = repo_tests_dir("TL01");
    let Ok(frames) = discover_frames_in_dir(&dir) else { return };
    let middle = &frames[frames.len() / 2];
    let sol = solve_frame(middle, &catalog, &OpticsOverride::default(), FocalSweep::Auto)
        .expect("solves");
    let img = load_linear(middle);
    let stars = detect_for_solve(&img, None);
    let cam = SolveCamera { width: img.width, height: img.height, focal_px: sol.focal_px, k1: sol.k1 };
    let r = sol.rotation_matrix();
    let (cx, cy) = cam.principal_point();
    let half_diag = (img.width as f64).hypot(img.height as f64) / 2.0;
    let mut rows = [(0.0f64, 0.0f64, 0.0f64, 0usize); 8];
    let mut rings = [(0.0f64, 0.0f64, 0usize); 6];
    for s in stars.iter().take(400) {
        let (x, y) = (s.x as f64, s.y as f64);
        let sky = r * Vector3::from(cam.ray(x, y));
        let tol = 4.0 / cam.focal_px;
        let found = catalog.cone([sky.x, sky.y, sky.z], tol, Some(1));
        let Some(&j) = found.first() else { continue };
        let q = r.transpose() * Vector3::from(catalog.vector(j, None));
        let Some((px, py)) = cam.project([q.x, q.y, q.z]) else { continue };
        let (dx, dy) = (x - px, y - py);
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
        compute: ComputeSettings { compute_mode: ComputeMode::Cpu, ..Default::default() },
        plate_solve: Some(PlateSolveConfig {
            catalog: Arc::new(catalog),
            optics: OpticsOverride::default(),
            budget: Duration::from_secs(10),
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
