//! The meteor scan inside whole runs, on synthetic sequences.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tlstack_core::image_buf::{DecodedFrame, LinearImage, SkyMask};
use tlstack_core::io::{decode_frame, save_image, InputColorSpace, OutputFormat, OutputGamma};
use tlstack_core::meteor::{scan_frames, MeteorCoordMode, MeteorExportConfig, MeteorSensitivity};
use tlstack_core::compute::ComputeMode;
use tlstack_core::pipeline::{
    preview_single_window, process_sequence, EdgeHandling, KeptMeteors, PreviewResult, RunReport, ScanMask, StackConfig,
};
use tlstack_core::transform::Orientation;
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
    // The app starts with a mask that is all sky: nobody has set one yet.
    let untouched = run(&paths, &folder.0.join("untouched"), Some(&SkyMask::full_sky(64, 64)), &cfg);
    assert_eq!(trails(&untouched), 0);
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
fn an_untouched_mask_does_not_align_the_scan_by_lamps() {
    let folder = Folder::new("scan_untouched_lamps");
    let (mut seq, _) = meteor_night();
    rocks(&mut seq);
    lamps(&mut seq);
    let paths = folder.save(&seq.frames);
    let layers = |name: &str, mask: Option<&SkyMask>| {
        let cfg = StackConfig { write_sequence: false, ..settings(&folder) };
        let report = run(&paths, &folder.0.join(name), mask, &cfg).meteor_report.expect("scanned");
        (report.meteor_count, std::fs::read(folder.0.join("layers.tif")).unwrap())
    };
    let none = layers("none", None);
    assert!(none == layers("untouched", Some(&SkyMask::full_sky(64, 64))));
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

/// Nine frames with one meteor in each of the frames 0, 4, 7 and 8, and the light of each meteor.
fn meteor_night() -> (SyntheticSequence, [(usize, f64); 4]) {
    let mut seq = night(9);
    let meteors = [
        (0, (90.0, 180.0), (230.0, 60.0)),
        (4, (300.0, 40.0), (400.0, 170.0)),
        (7, (450.0, 60.0), (590.0, 110.0)),
        (8, (120.0, 40.0), (150.0, 190.0)),
    ];
    let lights = meteors.map(|(frame, p0, p1)| {
        let before = seq.frames[frame].clone();
        streak(&mut seq.frames[frame], p0, p1, 0.5);
        (frame, added(&seq.frames[frame], &before))
    });
    (seq, lights)
}

/// Sum of the green light that `img` has more than `plain`.
fn added(img: &LinearImage, plain: &LinearImage) -> f64 {
    let pairs = img.data.iter().zip(&plain.data).skip(1).step_by(3);
    pairs.map(|(a, b)| (*a as f64 - *b as f64) / 65535.0).sum()
}

fn picture(path: &Path) -> LinearImage {
    match decode_frame(path, InputColorSpace::Linear).unwrap() {
        DecodedFrame::LinearRgb(img) => img,
        _ => panic!("not a picture"),
    }
}

fn keeping(folder: &Folder) -> StackConfig {
    StackConfig { meteor_export: None, keep_meteors: Some(MeteorSensitivity::Medium), ..settings(folder) }
}

/// Runs with and without the switch: the report, and what the switch added to each output.
/// Outputs without a meteor must be the same files.
fn kept(
    folder: &Folder,
    seq: &SyntheticSequence,
    paths: &[PathBuf],
    cfg: &StackConfig,
) -> (KeptMeteors, Vec<f64>) {
    let mask = Some(&seq.ground_truth_mask);
    let with = run(paths, &folder.0.join("with"), mask, cfg);
    let plain = run(paths, &folder.0.join("plain"), mask, &StackConfig { keep_meteors: None, ..cfg.clone() });
    assert_eq!(plain.kept_meteors, None);
    assert_eq!(with.output_paths.len(), plain.output_paths.len());
    let lights = with.output_paths.iter().zip(&plain.output_paths).map(|(a, b)| {
        match std::fs::read(a).unwrap() == std::fs::read(b).unwrap() {
            true => 0.0,
            false => added(&picture(a), &picture(b)),
        }
    });
    (with.kept_meteors.expect("meteors are kept"), lights.collect())
}

#[test]
fn each_meteor_is_in_exactly_one_output() {
    let folder = Folder::new("keep_once");
    let (seq, meteors) = meteor_night();
    let paths = folder.save(&seq.frames);
    let (full, all) = (EdgeHandling::FullWindowsOnly, EdgeHandling::KeepFrameCount);
    // The outputs that get the meteors of the frames 0, 4, 7 and 8.
    for (stride, edge_handling, outputs) in [
        (1, all, [Some(0), Some(4), Some(7), Some(8)]),
        (1, full, [Some(0), Some(3), Some(6), Some(6)]),
        (3, full, [Some(0), Some(1), Some(2), Some(2)]),
        (3, all, [Some(0), Some(1), Some(2), None]),
    ] {
        for mode in [StackMode::default(), StackMode::Median] {
            let mut cfg = StackConfig { stride, edge_handling, ..keeping(&folder) };
            cfg.stack.mode = mode;
            let name = format!("step {stride}, {edge_handling:?}, {mode:?}");
            let (report, lights) = kept(&folder, &seq, &paths, &cfg);
            let placed = outputs.iter().flatten().count();
            assert_eq!((report.count, report.frames.len(), report.not_placed), (placed, placed, 4 - placed), "{name}");
            assert_eq!(report.frames[1], "frame_04.tif", "{name}");
            for (k, got) in lights.iter().enumerate() {
                let mine = meteors.iter().zip(&outputs).filter(|(_, o)| **o == Some(k));
                let want: f64 = mine.map(|((_, light), _)| light).sum();
                assert!((got - want).abs() <= 0.15 * want, "{name}, output {k}: {got:.1} instead of {want:.1}");
            }
        }
    }
}

#[test]
fn a_passed_through_output_is_untouched() {
    let folder = Folder::new("keep_passthrough");
    let (mut seq, _) = meteor_night();
    // The reference of the second block shows no stars, and frame 3 beside it has a meteor.
    seq.frames[4] = LinearImage::new_zeroed(640, 400);
    streak(&mut seq.frames[3], (300.0, 40.0), (400.0, 170.0), 0.5);
    let paths = folder.save(&seq.frames);
    let (report, lights) = kept(&folder, &seq, &paths, &StackConfig { stride: 3, ..keeping(&folder) });
    assert_eq!((report.count, report.not_placed), (3, 1));
    assert_eq!(lights[1], 0.0);
}

#[test]
fn a_problem_leaves_the_run_as_without_the_switch() {
    let folder = Folder::new("keep_problem");
    let (seq, _) = meteor_night();
    let paths = folder.save(&seq.frames);
    let good = keeping(&folder);
    assert_eq!(good.keep_meteors_problem(), None);
    let mut mean = good.clone();
    mean.stack.mode = StackMode::Mean;
    let short = StackConfig { window_size: 2, ..good };
    for (cfg, why) in [(mean, "Mean shows each meteor"), (short, "at least 3 frames")] {
        assert!(cfg.keep_meteors_problem().unwrap().contains(why));
        let mask = Some(&seq.ground_truth_mask);
        let with = run(&paths, &folder.0.join("with"), mask, &cfg);
        assert_eq!(with.kept_meteors, None);
        let plain = run(&paths, &folder.0.join("plain"), mask, &StackConfig { keep_meteors: None, ..cfg });
        for (a, b) in with.output_paths.iter().zip(&plain.output_paths) {
            assert!(std::fs::read(a).unwrap() == std::fs::read(b).unwrap(), "{why}: {} differs", a.display());
        }
    }
}

#[test]
fn without_the_switch_no_other_frame_is_read() {
    let folder = Folder::new("keep_reads");
    let (seq, _) = meteor_night();
    let paths = folder.save(&seq.frames);
    // In no window of these settings.
    std::fs::write(&paths[3], "not a picture").unwrap();
    let on = StackConfig { stride: 6, edge_handling: EdgeHandling::KeepFrameCount, ..keeping(&folder) };
    let go = |cfg: &StackConfig| {
        let mask = Some(&seq.ground_truth_mask);
        process_sequence(&paths, &folder.0.join("out"), mask, &[], &[], cfg, None, |_| {}).is_ok()
    };
    assert!(go(&StackConfig { keep_meteors: None, ..on.clone() }));
    assert!(!go(&on), "the scan reads every frame");
}

#[test]
fn the_layers_and_the_kept_meteors_come_from_one_scan() {
    let folder = Folder::new("keep_and_layers");
    let (seq, _) = meteor_night();
    let paths = folder.save(&seq.frames);
    let both = StackConfig { keep_meteors: Some(MeteorSensitivity::Medium), ..settings(&folder) };
    let (report, _) = kept(&folder, &seq, &paths, &both);
    let layers = run(&paths, &folder.0.join("both"), Some(&seq.ground_truth_mask), &both).meteor_report.unwrap();
    assert_eq!((report.count, layers.meteor_count, layers.scanned_frames), (4, 4, 9));
}

#[test]
fn cpu_and_gpu_keep_the_same_meteor() {
    let folder = Folder::new("keep_gpu");
    let (seq, _) = meteor_night();
    let paths = folder.save(&seq.frames);
    let outputs = |mode: ComputeMode| {
        let mut cfg = keeping(&folder);
        cfg.compute.compute_mode = mode;
        let report = run(&paths, &folder.0.join(format!("{mode:?}")), Some(&seq.ground_truth_mask), &cfg);
        assert_eq!(report.kept_meteors.unwrap().count, 4);
        (report.compute_backend_used, report.output_paths)
    };
    let (label, gpu) = outputs(ComputeMode::Gpu);
    if !label.starts_with("GPU") {
        return;
    }
    for (a, b) in gpu.iter().zip(&outputs(ComputeMode::Cpu).1) {
        let (a, b) = (picture(a), picture(b));
        let near = a.data.iter().zip(&b.data).filter(|(x, y)| x.abs_diff(**y) <= 4).count();
        assert!(near as f64 >= 0.995 * a.data.len() as f64, "only {near} of {} values agree", a.data.len());
    }
}

/// The stacked preview as the app shows it, and the light of the meteors in it.
fn shown(preview: &PreviewResult) -> (LinearImage, f64) {
    let mut img = preview.stacked_image.clone();
    if let Some(light) = &preview.meteors {
        light.add_to(&mut img, Orientation::IDENTITY);
    }
    let light = added(&img, &preview.stacked_image);
    (img, light)
}

#[test]
fn the_preview_shows_the_meteors_of_the_export() {
    let folder = Folder::new("keep_preview");
    let (seq, meteors) = meteor_night();
    let paths = folder.save(&seq.frames);
    let mask = Some(&seq.ground_truth_mask);
    let light_of = |frame: usize| meteors.iter().find(|(f, _)| *f == frame).map_or(0.0, |(_, light)| *light);
    let near = |got: f64, want: f64| (got - want).abs() <= 0.15 * want;

    // Blocks: the reference shows the meteors of its whole block, any other frame its own.
    let blocks = StackConfig { stride: 3, ..keeping(&folder) };
    let export = run(&paths, &folder.0.join("blocks"), mask, &blocks).output_paths;
    for (output, reference) in [1, 4, 7].into_iter().enumerate() {
        let preview = preview_single_window(&paths, reference, mask, &[], &[], &blocks).unwrap();
        assert!(shown(&preview).0.data == picture(&export[output]).data, "block {output} differs");
    }
    for (frame, want) in [(0, light_of(0)), (3, 0.0), (8, light_of(8))] {
        let preview = preview_single_window(&paths, frame, mask, &[], &[], &blocks).unwrap();
        assert!(near(shown(&preview).1, want), "frame {frame}: {} instead of {want}", shown(&preview).1);
        assert_eq!(preview.meteors.is_some(), want > 0.0);
    }

    // Sliding windows reuse alignments in a run, so the last digits may differ.
    let sliding = StackConfig { edge_handling: EdgeHandling::KeepFrameCount, ..keeping(&folder) };
    let export = run(&paths, &folder.0.join("sliding"), mask, &sliding).output_paths;
    for frame in [4, 5, 7] {
        let preview = preview_single_window(&paths, frame, mask, &[], &[], &sliding).unwrap();
        let (img, light) = shown(&preview);
        assert!(near(light, light_of(frame)), "frame {frame}: {light}");
        let written = picture(&export[frame]);
        let apart: f64 = img.data.iter().zip(&written.data).map(|(a, b)| a.abs_diff(*b) as f64).sum();
        assert!(apart / (img.data.len() as f64) < 65.0, "frame {frame}: {apart}");
    }

    let off = StackConfig { keep_meteors: None, ..sliding };
    assert!(preview_single_window(&paths, 4, mask, &[], &[], &off).unwrap().meteors.is_none());
}

#[test]
fn the_preview_gives_back_the_mask_it_searched() {
    let folder = Folder::new("keep_preview_mask");
    let (mut seq, _) = meteor_night();
    rocks(&mut seq);
    let paths = folder.save(&seq.frames);
    let mut cfg = keeping(&folder);
    let first = preview_single_window(&paths, 4, None, &[], &[], &cfg).unwrap();
    let found = first.scan_mask.clone().expect("searched");
    cfg.found_scan_mask = Some(found);
    let second = preview_single_window(&paths, 4, None, &[], &[], &cfg).unwrap();
    assert!(second.scan_mask.is_none(), "not searched again");
    assert!(shown(&first).1 > 0.0 && shown(&first).0.data == shown(&second).0.data);
    let given = preview_single_window(&paths, 4, Some(&seq.ground_truth_mask), &[], &[], &cfg).unwrap();
    assert!(given.scan_mask.is_none());
}

#[test]
fn a_found_mask_keeps_its_note_and_a_failed_search_is_not_repeated() {
    let folder = Folder::new("scan_found_earlier");
    let mut seq = night(5);
    rocks(&mut seq);
    streak_on_the_ground(&mut seq, 2);
    let paths = folder.save(&seq.frames);
    let sky = Arc::new(seq.ground_truth_mask.clone());
    for (mask, searched_everywhere) in [(Some(sky), false), (None, true)] {
        let found = ScanMask { mask, note: Some("not sure".into()) };
        let cfg = StackConfig { found_scan_mask: Some(Arc::new(found)), ..settings(&folder) };
        let report = run(&paths, &folder.0.join("out"), Some(&SkyMask::full_sky(64, 64)), &cfg);
        assert_eq!(trails(&report) > 0, searched_everywhere);
        assert_eq!(report.scan_mask_note.as_deref(), Some("not sure"));
        // A mask of the user comes first, and nobody has to be warned about it.
        let report = run(&paths, &folder.0.join("out"), Some(&seq.ground_truth_mask), &cfg);
        assert_eq!((trails(&report), report.scan_mask_note), (0, None));
    }
}

#[test]
fn satellites_are_not_added() {
    let folder = Folder::new("keep_no_satellite");
    let seq = busy_night();
    let paths = folder.save(&seq.frames);
    let cfg = StackConfig { edge_handling: EdgeHandling::KeepFrameCount, ..keeping(&folder) };
    let (report, lights) = kept(&folder, &seq, &paths, &cfg);
    assert_eq!(report.count, 2);
    let with: Vec<usize> = (0..9).filter(|&k| lights[k] != 0.0).collect();
    assert_eq!(with, [1, 7], "{lights:?}");
}

#[test]
fn meteors_come_after_the_astro_stage_and_before_develop() {
    let folder = Folder::new("keep_order");
    let (seq, _) = meteor_night();
    let paths = folder.save(&seq.frames);
    let plain = keeping(&folder);
    let light = |cfg: &StackConfig| kept(&folder, &seq, &paths, cfg).1[3];
    let want = light(&plain);
    let mut astro = plain.clone();
    astro.astro.star_reduction_enabled = true;
    astro.astro.star_reduction_strength = 1.0;
    let got = light(&astro);
    assert!((got / want - 1.0).abs() < 0.05, "the astro stage leaves the meteor alone: {got} of {want}");
    let mut brighter = plain;
    brighter.develop.enabled = true;
    brighter.develop.exposure = -1.0;
    let got = light(&brighter);
    assert!((got / want - 0.5).abs() < 0.15, "develop works on the meteor: {got} of {want}");
}
