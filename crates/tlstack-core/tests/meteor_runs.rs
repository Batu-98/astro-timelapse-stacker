//! The meteor scan inside whole runs, on synthetic sequences.

use std::path::{Path, PathBuf};

use tlstack_core::image_buf::{LinearImage, SkyMask};
use tlstack_core::io::{save_image, InputColorSpace, OutputFormat, OutputGamma};
use tlstack_core::meteor::{scan_frames, MeteorCoordMode, MeteorExportConfig, MeteorSensitivity};
use tlstack_core::pipeline::{process_sequence, EdgeHandling, RunReport, StackConfig};
use tlstack_core::stack::{GroundMode, StackMode};
use tlstack_core::synthetic::{generate_synthetic_sequence, SyntheticSceneConfig, SyntheticSequence};

/// A folder that is removed again.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("tlstack_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }

    fn save(&self, frames: &[LinearImage]) -> Vec<PathBuf> {
        let save = |(i, img): (usize, &LinearImage)| {
            let path = self.0.join(format!("frame_{i:02}.tif"));
            save_image(img, &path, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
            path
        };
        frames.iter().enumerate().map(save).collect()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn night(frames: usize) -> SyntheticSequence {
    generate_synthetic_sequence(&SyntheticSceneConfig {
        width: 640,
        height: 400,
        num_frames: frames,
        rotation_per_frame_rad: 0.01,
        radial_distortion_k1: -0.10,
        noise_sigma: 0.015,
        num_stars: 150,
        satellite_frame: None,
        num_hot_pixels: 0,
    })
}

/// A line of light, brightest in the middle.
fn streak(img: &mut LinearImage, p0: (f32, f32), p1: (f32, f32), peak: f32) {
    let (dx, dy) = (p1.0 - p0.0, p1.1 - p0.1);
    let len = dx.hypot(dy);
    for y in 0..img.height {
        for x in 0..img.width {
            let v = (x as f32 - p0.0, y as f32 - p0.1);
            let along = (v.0 * dx + v.1 * dy) / (len * len);
            let beside = (v.0 * dy - v.1 * dx) / len;
            if (0.0..=1.0).contains(&along) {
                let light = peak * (std::f32::consts::PI * along).sin() * (-0.5 * (beside / 1.3).powi(2)).exp();
                let rgb = img.get_rgb_f32(x, y).map(|v| (v + light).min(1.0));
                img.set_rgb_f32(x, y, rgb);
            }
        }
    }
}

/// A cloud across the sky: `rise` px from dark to `light` at its edge, fading over `fade` times that
/// behind it.
fn cloud(img: &mut LinearImage, rise: f32, fade: f32, light: f32) {
    for y in 0..230 {
        for x in 0..img.width {
            let depth = (y as f32 - 60.0 - 0.2 * x as f32) / rise;
            let light = light * depth.clamp(0.0, 1.0) * (-(depth - 1.0).max(0.0) / fade).exp();
            let rgb = img.get_rgb_f32(x, y).map(|v| (v + light).min(1.0));
            img.set_rgb_f32(x, y, rgb);
        }
    }
}

/// Rocks: a sharp pattern on the ground, the same in every frame, for the search of a mask.
fn rocks(seq: &mut SyntheticSequence) {
    for img in &mut seq.frames {
        for y in 0..img.height {
            for x in 0..img.width {
                if seq.ground_truth_mask.get(x, y) < 0.5 {
                    let (a, b) = (x / 5, y / 4);
                    let level = 0.05 + 0.25 * ((a * 7 + b * 13 + a * b) % 5) as f32 / 4.0;
                    img.set_rgb_f32(x, y, [level; 3]);
                }
            }
        }
    }
}

/// A streak that lies wholly on the ground.
fn streak_on_the_ground(seq: &mut SyntheticSequence, frame: usize) {
    let mask = &seq.ground_truth_mask;
    let y = (0..mask.height - 30).find(|&y| (0..mask.width).all(|x| mask.get(x, y) < 0.01)).expect("ground") as f32;
    streak(&mut seq.frames[frame], (120.0, y + 14.0), (330.0, y + 22.0), 0.6);
}

fn settings(folder: &Folder) -> StackConfig {
    StackConfig {
        window_size: 3,
        input_color: InputColorSpace::Linear,
        output_gamma: OutputGamma::Linear,
        meteor_export: Some(MeteorExportConfig {
            output_path: folder.0.join("layers.tif"),
            sensitivity: MeteorSensitivity::Medium,
            coord_mode: MeteorCoordMode::Original,
        }),
        ..Default::default()
    }
}

fn run(frames: &[PathBuf], out: &Path, mask: Option<&SkyMask>, cfg: &StackConfig) -> RunReport {
    process_sequence(frames, out, mask, &[], &[], cfg, None, |_| {}).expect("run succeeds")
}

fn trails(report: &RunReport) -> usize {
    let r = report.meteor_report.as_ref().expect("scanned");
    r.meteor_count + r.plane_count + r.satellite_count
}

#[test]
fn all_sky_stacking_still_scans_only_the_sky() {
    let folder = Folder::new("scan_all_sky");
    let mut seq = night(5);
    streak_on_the_ground(&mut seq, 2);
    let paths = folder.save(&seq.frames);
    let mut cfg = settings(&folder);
    cfg.stack.ground_mode = GroundMode::AllSky;
    let report = run(&paths, &folder.0.join("out"), Some(&seq.ground_truth_mask), &cfg);
    assert_eq!(trails(&report), 0);
    assert_eq!(report.scan_mask_note, None);
}

#[test]
fn without_a_mask_the_scan_looks_for_one() {
    let folder = Folder::new("scan_finds_sky");
    let mut seq = night(7);
    rocks(&mut seq);
    streak_on_the_ground(&mut seq, 3);
    let paths = folder.save(&seq.frames);
    let cfg = settings(&folder);
    let with_scan = run(&paths, &folder.0.join("scan"), None, &cfg);
    assert_eq!(trails(&with_scan), 0);
    // The found mask is for the scan alone.
    let plain = run(&paths, &folder.0.join("plain"), None, &StackConfig { meteor_export: None, ..cfg });
    assert_eq!(with_scan.output_paths.len(), 5);
    for (a, b) in with_scan.output_paths.iter().zip(&plain.output_paths) {
        assert!(std::fs::read(a).unwrap() == std::fs::read(b).unwrap(), "{} differs", a.display());
    }
}

#[test]
fn an_unsure_mask_search_does_not_stop_the_run() {
    let folder = Folder::new("scan_two_frames");
    let mut seq = night(2);
    rocks(&mut seq);
    let paths = folder.save(&seq.frames);
    let cfg = StackConfig { window_size: 2, ..settings(&folder) };
    let report = run(&paths, &folder.0.join("out"), None, &cfg);
    assert_eq!(report.output_frames, 1);
    assert!(report.scan_mask_note.expect("a note").contains("Set a sky mask"));
}

#[test]
fn a_trail_is_found_with_its_faint_ends() {
    let mut seq = night(5);
    let (p0, p1) = ((80.0, 40.0), (480.0, 160.0));
    streak(&mut seq.frames[2], p0, p1, 0.12);
    let found = scan_frames(&seq.frames, Some(&seq.ground_truth_mask), MeteorSensitivity::Medium);
    let [trail] = &found[..] else { panic!("{found:?}") };
    let length = (trail.p1.0 - trail.p0.0).hypot(trail.p1.1 - trail.p0.1);
    assert!((385.0..=450.0).contains(&length), "{length} px of 418: {trail:?}");
}

#[test]
fn a_faint_band_of_cloud_is_no_trail() {
    let mut seq = night(5);
    // In the last frame, with neighbours on one side only.
    cloud(&mut seq.frames[4], 6.0, 1.0, 0.25);
    let found = scan_frames(&seq.frames, Some(&seq.ground_truth_mask), MeteorSensitivity::Medium);
    assert!(found.is_empty(), "{found:?}");
}

/// Lamps on the ground, brighter than the stars, in the same place in every frame.
fn lamps(seq: &mut SyntheticSequence) {
    for i in 0..160u32 {
        let (cx, cy) = (8 + (i * 97) % 624, 240 + (i * 53) % 155);
        if (cx - 4..cx + 5).any(|x| (cy - 4..cy + 5).any(|y| seq.ground_truth_mask.get(x, y) > 0.01)) {
            continue;
        }
        for img in &mut seq.frames {
            for (x, y) in (cx - 3..cx + 4).flat_map(|x| (cy - 3..cy + 4).map(move |y| (x, y))) {
                let d2 = (x as f32 - cx as f32).powi(2) + (y as f32 - cy as f32).powi(2);
                let rgb = img.get_rgb_f32(x, y).map(|v| (v + 0.9 * (-0.5 * d2 / 1.4).exp()).min(1.0));
                img.set_rgb_f32(x, y, rgb);
            }
        }
    }
}

/// Two meteors, near the start and the end, and a satellite in between.
fn busy_night() -> SyntheticSequence {
    let mut seq = night(9);
    lamps(&mut seq);
    streak(&mut seq.frames[1], (90.0, 180.0), (260.0, 60.0), 0.5);
    streak(&mut seq.frames[7], (300.0, 40.0), (420.0, 190.0), 0.5);
    for k in 0..4 {
        let x = 40.0 + 145.0 * k as f32;
        streak(&mut seq.frames[2 + k], (x, 20.0 + 0.15 * x), (x + 135.0, 20.0 + 0.15 * (x + 135.0)), 0.4);
    }
    seq
}

#[test]
fn the_scan_does_not_depend_on_the_window() {
    let folder = Folder::new("scan_windows");
    let seq = busy_night();
    let paths = folder.save(&seq.frames);
    let base = settings(&folder);
    let layers = &base.meteor_export.as_ref().unwrap().output_path;
    let scan = |name: &str, cfg: &StackConfig| {
        let _ = std::fs::remove_file(layers);
        let report = run(&paths, &folder.0.join("out"), Some(&seq.ground_truth_mask), cfg);
        let found = report.meteor_report.expect("scanned");
        let counts = (found.scanned_frames, found.meteor_count, found.satellite_count + found.plane_count);
        assert_eq!(counts, (9, 2, 4), "{name}");
        std::fs::read(layers).expect("layers written")
    };
    let alone = scan("scan alone", &StackConfig { write_sequence: false, ..base.clone() });
    let (mean, sigma) = (StackMode::Mean, StackMode::default());
    let (full, all) = (EdgeHandling::FullWindowsOnly, EdgeHandling::KeepFrameCount);
    for (window_size, stride, mode, edge_handling) in [
        (1, 1, mean, all),
        (3, 1, sigma, all),
        (3, 1, mean, full),
        (5, 1, sigma, full),
        (3, 3, sigma, all),
        (2, 6, mean, full),
        // Ends long before the last frame.
        (2, 8, mean, full),
    ] {
        let mut cfg = StackConfig { window_size, stride, edge_handling, ..base.clone() };
        cfg.stack.mode = mode;
        let name = format!("window {window_size}, step {stride}, {edge_handling:?}, {mode:?}");
        assert!(scan(&name, &cfg) == alone, "{name}: other layers");
    }
    // The stack then uses the stars of the ground too, the scan does not.
    let mut all_sky = base.clone();
    all_sky.stack.ground_mode = GroundMode::AllSky;
    assert!(scan("all sky", &all_sky) == alone, "all sky: other layers");
}

#[test]
fn the_scan_does_not_change_the_stack() {
    let folder = Folder::new("scan_same_stack");
    let seq = busy_night();
    let paths = folder.save(&seq.frames);
    for (window_size, stride) in [(5, 1), (3, 3), (2, 6)] {
        let mut cfg = StackConfig { window_size, stride, edge_handling: EdgeHandling::KeepFrameCount, ..settings(&folder) };
        let mask = Some(&seq.ground_truth_mask);
        let with_scan = run(&paths, &folder.0.join("scan"), mask, &cfg);
        cfg.meteor_export = None;
        let plain = run(&paths, &folder.0.join("plain"), mask, &cfg);
        assert_eq!(with_scan.output_paths.len(), plain.output_paths.len());
        for (a, b) in with_scan.output_paths.iter().zip(&plain.output_paths) {
            assert!(std::fs::read(a).unwrap() == std::fs::read(b).unwrap(), "{} differs", a.display());
        }
    }
}
