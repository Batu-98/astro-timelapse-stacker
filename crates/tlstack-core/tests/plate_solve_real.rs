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
