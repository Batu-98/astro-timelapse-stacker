//! Star correction on real frames, compared with the test script it was developed with (all
//! `#[ignore]`).
//!
//! Needs `TLSTACK_STAR_REF` pointing at the folder with the reference stacks and arrays; each
//! test prints a skip message and returns when it is not set.
//!
//! ```text
//! TLSTACK_STAR_REF=<folder> cargo test --release -p tlstack-core --test star_correct_real -- --ignored --nocapture --test-threads 1
//! ```

use std::path::{Path, PathBuf};
use std::time::Instant;

use tlstack_core::fits::decode_fits;
use tlstack_core::image_buf::{DecodedFrame, LinearImage, SkyMask};
use tlstack_core::npy::read_npy;
use tlstack_core::star_correct::{PartialMap, SkyFrame};

const AREA: usize = 45 * 45;

fn reference() -> Option<PathBuf> {
    let dir = std::env::var_os("TLSTACK_STAR_REF").map(PathBuf::from);
    if dir.is_none() {
        eprintln!("skipping: TLSTACK_STAR_REF not set");
    }
    dir
}

fn stack(path: &Path) -> LinearImage {
    match decode_fits(path).expect("stack decodes") {
        DecodedFrame::LinearRgb(img) => img,
        DecodedFrame::Bayer(_) => panic!("{} is not a stack", path.display()),
    }
}

fn mask(dir: &Path) -> SkyMask {
    SkyMask::load_png(&dir.join("mask.png")).expect("mask loads")
}

/// Values of a `<f4` or `<i4` array.
fn array(path: &Path) -> Vec<f32> {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let npy = read_npy(&bytes).expect("array reads");
    let words = npy.data.as_chunks::<4>().0.iter().copied();
    match npy.descr.trim_matches('\'') {
        "<f4" => words.map(f32::from_le_bytes).collect(),
        "<i4" => words.map(|b| i32::from_le_bytes(b) as f32).collect(),
        other => panic!("{}: unexpected type {other}", path.display()),
    }
}

fn median(mut v: Vec<f32>) -> f32 {
    v.sort_by(f32::total_cmp);
    v[v.len() / 2]
}

#[test]
#[ignore = "needs the reference folder"]
fn tl02_map_matches_the_test_script() {
    let Some(dir) = reference() else { return };
    let (img, mask) = (stack(&dir.join("stacked_00001.fits")), mask(&dir));
    let start = Instant::now();
    let map = PartialMap::learn(&SkyFrame::new(&img, Some(&mask)));
    eprintln!("learned in {:.2} s", start.elapsed().as_secs_f32());
    let (theirs, counts) = (array(&dir.join("map1_M.npy")), array(&dir.join("map1_n.npy")));
    let mut apart = Vec::new();
    for row in 0..12 {
        for col in 0..18 {
            let k = row * 18 + col;
            let (n, shape) = map.region(row, col);
            assert_eq!(n > 0, counts[k] > 0.0, "region {row},{col}: {n} stars, script {}", counts[k]);
            if n > 0 {
                let other = &theirs[k * 4 * AREA..][..AREA];
                apart.push(0.5 * shape.iter().zip(other).map(|(a, b)| (a - b).abs()).sum::<f32>());
            }
        }
    }
    let (middle, worst) = (median(apart.clone()), apart.iter().copied().fold(0.0, f32::max));
    eprintln!("{} regions, difference: median {middle:.3}, worst {worst:.3}", apart.len());
    assert!(middle < 0.05 && worst < 0.12, "median {middle}, worst {worst}");
}
