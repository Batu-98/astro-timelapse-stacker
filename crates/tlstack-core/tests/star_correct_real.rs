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
use tlstack_core::kdtree::KdTree;
use tlstack_core::npy::read_npy;
use tlstack_core::star_correct::{
    apply_fixes, fixes_from_one_frame, measure_stars, PartialMap, SkyFrame, SmearMap, StarMeasure,
};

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

/// The map the test script used, merged from six stacks.
fn merged_map(dir: &Path) -> SmearMap {
    let [shapes, sharp, smear] = ["map_M.npy", "map_SH.npy", "map_score.npy"].map(|f| array(&dir.join(f)));
    SmearMap::from_raw(6048, 4024, shapes, &sharp, smear)
}

#[test]
#[ignore = "needs the reference folder"]
fn tl02_measurements_match_the_test_script() {
    let Some(dir) = reference() else { return };
    let (img, mask, map) = (stack(&dir.join("stacked_00021.fits")), mask(&dir), merged_map(&dir));
    let start = Instant::now();
    let frame = SkyFrame::new(&img, Some(&mask));
    let prepared = start.elapsed().as_secs_f32();
    let stars = measure_stars(&frame, &map);
    let total = start.elapsed().as_secs_f32();
    // x, y, flux, snr, smear, near, peak, then core and wings for red, green and blue.
    let theirs = array(&dir.join("m21.npy"));
    let rows: Vec<&[f32; 13]> = theirs.as_chunks::<13>().0.iter().collect();
    let tree = KdTree::new(stars.iter().map(|s| [s.x as f64, s.y as f64]).collect());
    let seen: Vec<_> = rows.iter().filter(|r| r[3] > 8.0).collect();
    let pairs: Vec<_> = seen
        .iter()
        .filter_map(|r| tree.nearest(&[r[0] as f64, r[1] as f64], 0.5).map(|(i, _)| (stars[i], ***r)))
        .collect();
    let share = pairs.len() as f32 / seen.len() as f32;
    let flux = median(pairs.iter().map(|(s, r)| (s.flux / r[2] - 1.0).abs()).collect());
    let bright: Vec<_> = pairs.iter().filter(|(s, r)| r[3] > 60.0 && s.smear > 0.2).collect();
    for c in 0..3 {
        for part in 0..2 {
            let d = median(bright.iter().map(|(s, r)| (s.amps[c][part] / r[7 + 2 * c + part] - 1.0).abs()).collect());
            eprintln!("  bright smeared stars, colour {c}, {}: {d:.3}", ["core", "wings"][part]);
        }
    }
    eprintln!(
        "{} stars (script {}), {:.1}% of its stars above SNR 8 found, flux apart {flux:.4}; \
         prepared in {prepared:.2} s, measured in {:.2} s",
        stars.len(),
        rows.len(),
        100.0 * share,
        total - prepared
    );
    assert!(share >= 0.97, "{share}");
    assert!(flux < 0.03, "{flux}");
}

/// The stars the test script measured on a window.
fn script_stars(path: &Path) -> Vec<StarMeasure> {
    let smooth = |a: f32, b: f32, x: f32| {
        let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    array(path)
        .as_chunks::<13>()
        .0
        .iter()
        .map(|r| StarMeasure {
            x: r[0],
            y: r[1],
            flux: r[2],
            snr: r[3],
            smear: r[4],
            near: r[5],
            clip: smooth(0.75, 0.95, r[6]),
            amps: [[r[7], r[8]], [r[9], r[10]], [r[11], r[12]]],
            // The script draws a round star with the light of its core and wings.
            light: [0, 1, 2].map(|c| 0.5 * (r[7 + 2 * c] + r[8 + 2 * c])),
        })
        .collect()
}

#[test]
#[ignore = "needs the reference folder"]
fn tl02_corrected_frame_matches() {
    let Some(dir) = reference() else { return };
    let (img, mask, map) = (stack(&dir.join("stacked_00021.fits")), mask(&dir), merged_map(&dir));
    let theirs = stack(&dir.join("one21.fits"));
    let frame = SkyFrame::new(&img, Some(&mask));
    let fixes = fixes_from_one_frame(&script_stars(&dir.join("m21.npy")));
    let mut ours = img.clone();
    let start = Instant::now();
    apply_fixes(&mut ours, &frame, &map, &fixes);
    eprintln!("corrected in {:.2} s", start.elapsed().as_secs_f32());
    let noise = {
        let g: Vec<f32> = img.data.chunks(3).step_by(97).map(|p| p[1] as f32).collect();
        let steps: Vec<f32> = g.windows(2).map(|w| (w[0] - w[1]).abs()).collect();
        1.4826 * median(steps) / 2f32.sqrt()
    };
    let sky: Vec<usize> = (0..mask.alpha.len()).filter(|i| mask.alpha[*i] >= 0.70).collect();
    // Share of the sky pixels that differ from the script's result by more than `limit`.
    let apart = |img: &LinearImage, limit: f32| {
        let far = |i: &&usize| (0..3).any(|c| (img.data[3 * **i + c] as f32 - theirs.data[3 * **i + c] as f32).abs() > limit);
        sky.iter().filter(far).count() as f32 / sky.len() as f32
    };
    let (before, share) = (apart(&img, 2.0 * noise), apart(&ours, 2.0 * noise));
    eprintln!(
        "noise {noise:.0}; apart by more than 2 noise units: {:.3}% of the sky, {:.3}% before the correction; \
         by more than half a unit: {:.3}%",
        100.0 * share,
        100.0 * before,
        100.0 * apart(&ours, 0.5 * noise)
    );
    let ground = (0..mask.alpha.len())
        .filter(|i| mask.alpha[*i] < 0.70 && ours.data[3 * i..3 * i + 3] != img.data[3 * i..3 * i + 3])
        .count();
    assert!(before > 0.005, "the correction itself is too small to compare: {before}");
    assert_eq!(ground, 0);
    // The port matched the script (0.000% apart) until the acceptance test on four nights changed
    // three rules on purpose: stars from SNR 100 on are replaced as a whole, no dark rings, and
    // full strength from a smear of 0.25 on.
    assert!(share < 0.6 * before, "{share}, before the correction {before}");
}

/// Time for one 24 MP frame on an idle computer: prepare, find and measure, correct.
#[test]
#[ignore = "needs the reference folder"]
fn tl02_speed() {
    let Some(dir) = reference() else { return };
    let (img, mask, map) = (stack(&dir.join("stacked_00021.fits")), mask(&dir), merged_map(&dir));
    let mut times = Vec::new();
    for _ in 0..3 {
        let mut out = img.clone();
        let start = Instant::now();
        let frame = SkyFrame::new(&img, Some(&mask));
        let prepared = start.elapsed().as_secs_f32();
        let stars = measure_stars(&frame, &map);
        let measured = start.elapsed().as_secs_f32();
        apply_fixes(&mut out, &frame, &map, &fixes_from_one_frame(&stars));
        let all = start.elapsed().as_secs_f32();
        eprintln!("prepare {prepared:.2} s, measure {:.2} s, correct {:.2} s", measured - prepared, all - measured);
        times.push(all);
    }
    let typical = median(times);
    eprintln!("{typical:.2} s per frame");
    assert!(typical < 5.0);
}
