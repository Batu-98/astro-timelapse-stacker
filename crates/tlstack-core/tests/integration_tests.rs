#![allow(clippy::field_reassign_with_default)]

use tlstack_core::align::{align_stars, AlignConfig, StarTransform};
use tlstack_core::calibration::{build_master_dark, build_master_flat, calibrate_rgb};
use tlstack_core::image_buf::{float_to_u16, DecodedFrame, LinearImage, SkyMask};
use tlstack_core::io::{save_image, InputColorSpace, OutputFormat, OutputGamma};
use tlstack_core::pipeline::{process_sequence, EdgeHandling, StackConfig};
use tlstack_core::stack::{stack_window, GroundMode, StackMode, StackParams};
use tlstack_core::stars::{detect_stars, StarDetectConfig};
use tlstack_core::synthetic::{generate_synthetic_sequence, SyntheticSceneConfig};

fn rmse_masked(a: &LinearImage, b: &LinearImage, mask: &SkyMask, sky_region: bool) -> f64 {
    let mut sum_sq = 0.0f64;
    let mut count = 0usize;
    const INV: f64 = 1.0 / 65535.0;
    for y in 16..(a.height - 16) {
        for x in 16..(a.width - 16) {
            let m = mask.get(x, y);
            let keep = if sky_region { m >= 0.99 } else { m <= 0.01 };
            if !keep {
                continue;
            }
            let idx = ((y as usize) * (a.width as usize) + (x as usize)) * 3;
            for c in 0..3 {
                let d = (a.data[idx + c] as f64 - b.data[idx + c] as f64) * INV;
                sum_sq += d * d;
                count += 1;
            }
        }
    }
    (sum_sq / count.max(1) as f64).sqrt()
}

#[test]
fn test_snr_improvement_freeze_ground_and_satellite_removal() {
    let cfg = SyntheticSceneConfig {
        width: 480,
        height: 320,
        num_frames: 5,
        rotation_per_frame_rad: 0.014,
        radial_distortion_k1: -0.18,
        noise_sigma: 0.030,
        num_stars: 130,
        satellite_frame: Some(2), // Worst-case: satellite crosses the CENTER reference frame!
        num_hot_pixels: 35,
    };
    let seq = generate_synthetic_sequence(&cfg);
    let ref_idx = 2usize;
    let feathered_mask = seq.ground_truth_mask.feathered(6.0);

    // Clean hot pixels on each frame before stacking (same as pipeline)
    let mut clean_frames = seq.frames.clone();
    for f in &mut clean_frames {
        calibrate_rgb(f, None, None, Some(5.0)).unwrap();
    }

    let star_cfg = StarDetectConfig::default();
    let stars: Vec<_> = clean_frames
        .iter()
        .map(|f| detect_stars(f, Some(&seq.ground_truth_mask), &star_cfg))
        .collect();
    assert!(
        stars[ref_idx].len() >= 40,
        "Expected >= 40 detected sky stars, got {}",
        stars[ref_idx].len()
    );

    let align_cfg = AlignConfig::default();
    let mut transforms = Vec::new();
    for (k, st) in stars.iter().enumerate() {
        if k == ref_idx {
            transforms.push(StarTransform::identity());
        } else {
            let tf = align_stars(&stars[ref_idx], st, cfg.width, cfg.height, &align_cfg)
                .expect("star alignment should succeed");
            assert!(
                tf.inlier_count >= 25,
                "Expected >= 25 inliers for frame {}, got {}",
                k,
                tf.inlier_count
            );
            assert!(
                tf.rms_error_px < 0.75,
                "Expected sub-pixel alignment RMS < 0.75px, got {:.3}px",
                tf.rms_error_px
            );
            transforms.push(tf);
        }
    }

    let refs: Vec<&LinearImage> = clean_frames.iter().collect();
    let stack_params = StackParams {
        mode: StackMode::KappaSigma { kappa: 2.5 },
        ground_mode: GroundMode::WindowStack,
        bright_outlier_guard_n2: true,
        normalize_sky_brightness: true,
        match_reference: false,
    };
    let stacked = stack_window(
        &refs,
        &transforms,
        ref_idx,
        Some(&feathered_mask),
        &stack_params,
    );

    let raw_sky_err = rmse_masked(&seq.frames[ref_idx], &seq.clean_reference, &seq.ground_truth_mask, true);
    let stacked_sky_err = rmse_masked(&stacked, &seq.clean_reference, &seq.ground_truth_mask, true);
    let raw_gnd_err = rmse_masked(&seq.frames[ref_idx], &seq.clean_reference, &seq.ground_truth_mask, false);
    let stacked_gnd_err = rmse_masked(&stacked, &seq.clean_reference, &seq.ground_truth_mask, false);

    println!(
        "Sky RMSE: raw={:.5} -> stacked={:.5} ({:.2}x reduction) | Ground RMSE: raw={:.5} -> stacked={:.5} ({:.2}x reduction)",
        raw_sky_err,
        stacked_sky_err,
        raw_sky_err / stacked_sky_err,
        raw_gnd_err,
        stacked_gnd_err,
        raw_gnd_err / stacked_gnd_err
    );

    // Sky RMSE must drop dramatically (both sensor noise reduction AND satellite streak removal!)
    assert!(
        stacked_sky_err < raw_sky_err * 0.55,
        "Expected >1.8x sky RMSE improvement, got {:.2}x",
        raw_sky_err / stacked_sky_err
    );
    // Ground RMSE must also drop cleanly (~sqrt(5) = 2.23x) without motion blur!
    assert!(
        stacked_gnd_err < raw_gnd_err * 0.58,
        "Expected >1.7x ground RMSE improvement, got {:.2}x",
        raw_gnd_err / stacked_gnd_err
    );

    // Verify satellite trail pixels near center of diagonal line were suppressed
    let sat_x = (cfg.width as f32 * 0.50) as u32;
    let sat_y = (cfg.height as f32 * 0.33) as u32;
    let raw_sat = seq.frames[ref_idx].get_rgb_f32(sat_x, sat_y)[0];
    let clean_sat = seq.clean_reference.get_rgb_f32(sat_x, sat_y)[0];
    let stacked_sat = stacked.get_rgb_f32(sat_x, sat_y)[0];
    assert!(
        (raw_sat - clean_sat).abs() > 0.25,
        "Sanity check: satellite trail should be bright on reference frame"
    );
    assert!(
        (stacked_sat - clean_sat).abs() < 0.08,
        "Sigma-clipping should remove satellite trail (stacked={:.3}, clean={:.3})",
        stacked_sat,
        clean_sat
    );
}

#[test]
fn test_wide_angle_local_mesh_reduces_distortion_error() {
    let cfg = SyntheticSceneConfig {
        width: 560,
        height: 360,
        num_frames: 5,
        rotation_per_frame_rad: 0.028, // Stronger rotation to amplify wide-angle radial distortion
        radial_distortion_k1: -0.26,
        noise_sigma: 0.010,
        num_stars: 180,
        satellite_frame: None,
        num_hot_pixels: 0,
    };
    let seq = generate_synthetic_sequence(&cfg);
    let star_cfg = StarDetectConfig::default();
    let s_ref = detect_stars(&seq.frames[2], Some(&seq.ground_truth_mask), &star_cfg);
    let s_far = detect_stars(&seq.frames[0], Some(&seq.ground_truth_mask), &star_cfg);

    let tf_global = align_stars(
        &s_ref,
        &s_far,
        cfg.width,
        cfg.height,
        &AlignConfig {
            enable_local_mesh: false,
            ..Default::default()
        },
    )
    .unwrap();
    let tf_mesh = align_stars(
        &s_ref,
        &s_far,
        cfg.width,
        cfg.height,
        &AlignConfig {
            enable_local_mesh: true,
            ..Default::default()
        },
    )
    .unwrap();

    println!(
        "Wide-angle alignment RMS: global_only={:.3}px vs local_mesh={:.3}px (inliers={})",
        tf_global.rms_error_px, tf_mesh.rms_error_px, tf_mesh.inlier_count
    );
    assert!(tf_mesh.local_mesh.is_some(), "Local mesh should activate on distorted sky");
    assert!(
        tf_mesh.rms_error_px < tf_global.rms_error_px * 0.75,
        "Local mesh should clearly outperform global homography alone ({:.3} vs {:.3})",
        tf_mesh.rms_error_px,
        tf_global.rms_error_px
    );
}

#[test]
fn test_dark_and_flat_calibration_accuracy() {
    let (w, h) = (64u32, 64u32);
    // Dark bias = 0.05; Flat vignetting drops to 0.5 at corners; True sky signal = 0.20 everywhere
    let mut dark = LinearImage::new_zeroed(w, h);
    let mut flat = LinearImage::new_zeroed(w, h);
    let mut light = LinearImage::new_zeroed(w, h);

    for y in 0..h {
        for x in 0..w {
            let dx = (x as f32 - 32.0) / 32.0;
            let dy = (y as f32 - 32.0) / 32.0;
            let vig = (1.0 - 0.25 * (dx * dx + dy * dy)).clamp(0.4, 1.0);
            dark.set_rgb_f32(x, y, [0.05, 0.05, 0.05]);
            flat.set_rgb_f32(x, y, [0.6 * vig, 0.6 * vig, 0.6 * vig]);
            let sig = 0.20 * vig + 0.05;
            light.set_rgb_f32(x, y, [sig, sig, sig]);
        }
    }
    // Inject one hot pixel
    light.data[(20 * w as usize + 20) * 3] = float_to_u16(0.99);

    let md = build_master_dark(&[DecodedFrame::LinearRgb(dark)]).unwrap();
    let mf = build_master_flat(&[DecodedFrame::LinearRgb(flat)]).unwrap();
    calibrate_rgb(&mut light, Some(&md), Some(&mf), Some(5.0)).unwrap();

    let center = light.get_rgb_f32(32, 32)[0];
    let corner = light.get_rgb_f32(4, 4)[0];
    let hot = light.get_rgb_f32(20, 20)[0];
    // Flat correction should equalize corner and center brightness cleanly
    assert!(
        (center - corner).abs() < 0.015,
        "Flat calibration failed to remove vignetting: center={center:.4}, corner={corner:.4}"
    );
    assert!(
        (hot - center).abs() < 0.03,
        "Hot pixel was not cleaned: hot={hot:.4}, center={center:.4}"
    );
}

#[test]
fn test_ring_buffer_end_to_end_sequence_io() {
    let tmp = std::env::temp_dir().join("tlstack_test_e2e_v1");
    let _ = std::fs::remove_dir_all(&tmp);
    let in_dir = tmp.join("in");
    let out_dir = tmp.join("out");
    std::fs::create_dir_all(&in_dir).unwrap();

    let syn = generate_synthetic_sequence(&SyntheticSceneConfig {
        width: 240,
        height: 160,
        num_frames: 5,
        num_stars: 80,
        ..Default::default()
    });

    let mut paths = Vec::new();
    for (i, img) in syn.frames.iter().enumerate() {
        let p = in_dir.join(format!("img_{:03}.tif", i + 1));
        save_image(img, &p, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
        paths.push(p);
    }

    let mut cfg = StackConfig::default();
    cfg.window_size = 3;
    cfg.stride = 1;
    cfg.edge_handling = EdgeHandling::FullWindowsOnly;
    cfg.input_color = InputColorSpace::Linear;
    cfg.output_gamma = OutputGamma::Linear;
    cfg.output_format = OutputFormat::Tiff16;

    let report = process_sequence(
        &paths,
        &out_dir,
        Some(&syn.ground_truth_mask),
        &[],
        &[],
        &cfg,
        None,
        |_| {},
    )
    .unwrap();

    assert_eq!(report.input_frames, 5);
    assert_eq!(report.output_frames, 3); // 5 - 3 + 1 = 3 full windows
    assert_eq!(report.output_paths.len(), 3);
    for p in &report.output_paths {
        assert!(p.exists(), "Expected output file {}", p.display());
    }

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_bayer_pre_demosaic_calibration_and_demosaic() {
    use tlstack_core::calibration::calibrate_bayer;
    use tlstack_core::demosaic::demosaic_bayer;
    use tlstack_core::image_buf::{BayerImage, CfaPattern};

    let (w, h) = (64u32, 64u32);
    let make_bayer = |fill_fn: &dyn Fn(u32, u32) -> f32| -> BayerImage {
        let mut data = vec![0.0f32; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                data[(y * w + x) as usize] = fill_fn(x, y);
            }
        }
        BayerImage {
            width: w,
            height: h,
            cfa: CfaPattern::Rggb,
            data,
            black_levels: [512.0; 4],
            white_levels: [16383.0; 4],
            wb_multipliers: [1.0, 1.0, 1.0],
            cam_to_srgb: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        }
    };

    // Dark frame = constant 512 bias + 100 dark current
    let dark = make_bayer(&|_, _| 612.0);
    // Flat frame with corner vignetting
    let flat = make_bayer(&|x, y| {
        let dx = (x as f32 - 32.0) / 32.0;
        let dy = (y as f32 - 32.0) / 32.0;
        let vig = (1.0 - 0.25 * (dx * dx + dy * dy)).clamp(0.4, 1.0);
        512.0 + 8000.0 * vig
    });
    // Light frame with uniform gray signal affected by same vignetting + dark bias + 1 stuck hot pixel
    let mut light = make_bayer(&|x, y| {
        let dx = (x as f32 - 32.0) / 32.0;
        let dy = (y as f32 - 32.0) / 32.0;
        let vig = (1.0 - 0.25 * (dx * dx + dy * dy)).clamp(0.4, 1.0);
        612.0 + 4000.0 * vig
    });
    light.data[(30 * w + 30) as usize] = 16000.0; // Hot pixel

    let md = build_master_dark(&[DecodedFrame::Bayer(dark)]).unwrap();
    let mf = build_master_flat(&[DecodedFrame::Bayer(flat)]).unwrap();
    calibrate_bayer(&mut light, Some(&md), Some(&mf), Some(5.0)).unwrap();

    let rgb = demosaic_bayer(&light);
    let center = rgb.get_rgb_f32(32, 32);
    let corner = rgb.get_rgb_f32(6, 6);
    let hot_spot = rgb.get_rgb_f32(30, 30);

    assert!(
        (center[0] - corner[0]).abs() < 0.02,
        "Bayer flat calibration failed: center={:.4} corner={:.4}",
        center[0],
        corner[0]
    );
    assert!(
        (hot_spot[0] - center[0]).abs() < 0.02,
        "Bayer hot pixel was not removed: hot={:.4} center={:.4}",
        hot_spot[0],
        center[0]
    );
    // Gray signal should demosaic to equal R, G, B
    assert!((center[0] - center[1]).abs() < 0.01 && (center[1] - center[2]).abs() < 0.01);
}

#[test]
#[ignore = "Requires local ~596 MB Nikon NEF dataset in tests/TL01; run with -- --ignored"]
fn test_real_nef_tl01_sliding_window_smoke() {
    use std::path::Path;
    use tlstack_core::io::{decode_frame, discover_frames_in_dir};

    let tl01_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("tests")
        .join("TL01");
    assert!(
        tl01_dir.is_dir(),
        "Expected real-RAW dataset directory at {}",
        tl01_dir.display()
    );

    let frames = discover_frames_in_dir(&tl01_dir).unwrap();
    assert!(
        frames.len() >= 3,
        "Expected at least 3 frames in {}, got {}",
        tl01_dir.display(),
        frames.len()
    );
    // Test sliding windows [1,2] and [2,3] using the first 3 NEF frames
    let sample_frames = &frames[..3];

    let tmp = std::env::temp_dir().join("tlstack_test_real_nef_tl01");
    let _ = std::fs::remove_dir_all(&tmp);
    let out_dir = tmp.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();

    // Horizon at 0.8 of frame height (top 80% sky, bottom 20% ground)
    let sky_mask = SkyMask::from_horizon_line(1000, 1000, 800.0, 800.0, 2.0);

    let mut cfg = StackConfig::default();
    cfg.window_size = 2;
    cfg.stride = 1;
    cfg.edge_handling = EdgeHandling::FullWindowsOnly;
    cfg.stack.mode = StackMode::KappaSigma { kappa: 2.5 };
    cfg.stack.ground_mode = GroundMode::WindowStack;
    cfg.output_format = OutputFormat::Tiff16;
    cfg.output_gamma = OutputGamma::Srgb;

    let report = process_sequence(
        sample_frames,
        &out_dir,
        Some(&sky_mask),
        &[],
        &[],
        &cfg,
        None,
        |_| {},
    )
    .unwrap();

    assert_eq!(report.input_frames, 3);
    assert_eq!(report.output_frames, 2);
    assert_eq!(report.output_paths.len(), 2);
    for p in &report.output_paths {
        assert!(p.exists(), "Expected output file {}", p.display());
        let file_len = std::fs::metadata(p).unwrap().len();
        assert!(
            file_len > 1_000_000,
            "Expected >1 MB 16-bit TIFF output, got {} bytes at {}",
            file_len,
            p.display()
        );
    }
    assert!(
        report.avg_matched_stars >= 100.0,
        "Expected >= 100 matched stars on TL01 sky, got {:.1}",
        report.avg_matched_stars
    );
    assert!(
        report.avg_rms_error_px > 0.0 && report.avg_rms_error_px < 1.5,
        "Expected healthy sub/near-pixel alignment RMS in (0, 1.5), got {:.3}px",
        report.avg_rms_error_px
    );

    let decoded = decode_frame(&report.output_paths[0], InputColorSpace::Srgb).unwrap();
    let img = match decoded {
        DecodedFrame::LinearRgb(img) => img,
        DecodedFrame::Bayer(_) => panic!("Expected RGB TIFF output, got Bayer"),
    };
    assert!(
        img.width >= 4000 && img.height >= 3000,
        "Expected full-res D5300 output (>=4000x3000), got {}x{}",
        img.width,
        img.height
    );

    let mut sum = 0.0f64;
    let mut count = 0usize;
    for y in (0..img.height).step_by(64) {
        for x in (0..img.width).step_by(64) {
            let rgb = img.get_rgb_f32(x, y);
            sum += (rgb[0] + rgb[1] + rgb[2]) as f64 / 3.0;
            count += 1;
        }
    }
    let mean = sum / count.max(1) as f64;
    assert!(
        mean > 0.001 && mean < 0.95,
        "Expected non-blank, unclipped sampled mean brightness in (0.001, 0.95), got {:.6}",
        mean
    );

    println!(
        "TL01 smoke test: {} outputs in {:.2}s ({:.2} fps) | avg stars={:.1}, avg RMS={:.2}px | {}x{} | sampled mean={:.4} | peak_ram={:.0} MB",
        report.output_frames,
        report.elapsed_secs,
        report.output_frames as f64 / report.elapsed_secs.max(1e-6),
        report.avg_matched_stars,
        report.avg_rms_error_px,
        img.width,
        img.height,
        mean,
        report.peak_rss_mb.unwrap_or(0.0)
    );
    let t = report.stage_timings;
    println!(
        "TL01 smoke timings: decode+cal={:.2}s | demosaic={:.2}s | stars={:.2}s | align={:.2}s | stack={:.2}s | write={:.2}s",
        t.decode_calibrate_secs, t.demosaic_secs, t.star_detect_secs, t.align_secs, t.stack_secs, t.write_secs
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_bayer_master_flat_512x512_all_phases() {
    use tlstack_core::calibration::{calibrate_bayer, MasterFlat};
    use tlstack_core::demosaic::demosaic_bayer;
    use tlstack_core::image_buf::{BayerImage, CfaPattern};

    let (w, h) = (512u32, 512u32);
    let make_bayer = |fill_fn: &dyn Fn(u32, u32) -> f32| -> BayerImage {
        let mut data = vec![0.0f32; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                data[(y * w + x) as usize] = fill_fn(x, y);
            }
        }
        BayerImage {
            width: w,
            height: h,
            cfa: CfaPattern::Rggb,
            data,
            black_levels: [512.0; 4],
            white_levels: [16383.0; 4],
            wb_multipliers: [1.0, 1.0, 1.0],
            cam_to_srgb: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        }
    };

    // Distinct per-phase flat levels (at 512x512, the old naive 1D stride produced step=4 and missed phases 1..3)
    let phase_vals = [2000.0f32, 4000.0, 3500.0, 1800.0];
    let uniform_flat = make_bayer(&|x, y| 512.0 + phase_vals[CfaPattern::phase(x, y)]);
    let mf_uniform = build_master_flat(&[DecodedFrame::Bayer(uniform_flat)]).unwrap();
    let inv_gain = match &mf_uniform {
        MasterFlat::Bayer { inv_gain, .. } => inv_gain,
        MasterFlat::Rgb { .. } => panic!("Expected Bayer master flat"),
    };
    for (px, py) in [(0, 0), (1, 0), (0, 1), (1, 1), (256, 256), (257, 256), (256, 257), (257, 257)] {
        let g = inv_gain[(py * w + px) as usize];
        assert!(
            (g - 1.0).abs() < 1e-4,
            "Phase ({px},{py}) inv_gain should be 1.0 on uniform 512x512 flat, got {g}"
        );
    }

    // Now test 512x512 vignetted flat + light demosaic
    let vig_fn = |x: u32, y: u32| -> f32 {
        let dx = (x as f32 - 256.0) / 256.0;
        let dy = (y as f32 - 256.0) / 256.0;
        (1.0 - 0.25 * (dx * dx + dy * dy)).clamp(0.4, 1.0)
    };
    let vig_flat = make_bayer(&|x, y| 512.0 + 6000.0 * vig_fn(x, y));
    let mut light = make_bayer(&|x, y| 512.0 + 3000.0 * vig_fn(x, y));
    let mf_vig = build_master_flat(&[DecodedFrame::Bayer(vig_flat)]).unwrap();
    calibrate_bayer(&mut light, None, Some(&mf_vig), None).unwrap();

    let rgb = demosaic_bayer(&light);
    let center = rgb.get_rgb_f32(256, 256);
    let corner = rgb.get_rgb_f32(16, 16);
    assert!(
        (center[0] - center[1]).abs() < 0.01 && (center[1] - center[2]).abs() < 0.01,
        "Expected neutral RGB at center after 512x512 Bayer flat, got {:?}",
        center
    );
    assert!(
        (center[0] - corner[0]).abs() < 0.02,
        "Expected corner vignetting corrected at 512x512: center={:.4} corner={:.4}",
        center[0],
        corner[0]
    );
}

#[test]
fn test_dimension_mismatch_with_mask_returns_error_no_panic() {
    use tlstack_core::pipeline::preview_single_window;
    use tlstack_core::TlError;

    let tmp = std::env::temp_dir().join("tlstack_test_dim_mismatch");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    let p0 = tmp.join("f_001.tif");
    let p1 = tmp.join("f_002.tif");
    let p2 = tmp.join("f_003.tif");
    save_image(&LinearImage::new_zeroed(160, 120), &p0, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
    save_image(&LinearImage::new_zeroed(160, 120), &p1, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
    save_image(&LinearImage::new_zeroed(240, 180), &p2, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();

    let mask = SkyMask::from_horizon_line(160, 120, 80.0, 80.0, 2.0);
    let mut cfg = StackConfig::default();
    cfg.window_size = 3;
    cfg.stride = 1;
    cfg.input_color = InputColorSpace::Linear;

    let out_dir = tmp.join("out");
    let err = process_sequence(
        &[p0.clone(), p1.clone(), p2.clone()],
        &out_dir,
        Some(&mask),
        &[],
        &[],
        &cfg,
        None,
        |_| {},
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            TlError::DimensionMismatch {
                expected_w: 160,
                expected_h: 120,
                got_w: 240,
                got_h: 180
            }
        ),
        "Expected DimensionMismatch, got {err:?}"
    );

    let prev_err = preview_single_window(&[p0, p1, p2], 1, Some(&mask), &[], &[], &cfg).unwrap_err();
    assert!(
        matches!(
            prev_err,
            TlError::DimensionMismatch {
                expected_w: 160,
                expected_h: 120,
                got_w: 240,
                got_h: 180
            }
        ),
        "Expected DimensionMismatch in preview, got {prev_err:?}"
    );

    // Direct detect_stars with mismatched mask must also never panic
    let big = LinearImage::new_zeroed(240, 180);
    let small_mask = SkyMask::from_horizon_line(64, 48, 30.0, 30.0, 1.0);
    let _ = detect_stars(&big, Some(&small_mask), &StarDetectConfig::default());

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_discover_frames_deduplicates_raw_jpeg_pairs() {
    use tlstack_core::io::discover_frames_in_dir;

    let tmp = std::env::temp_dir().join("tlstack_test_raw_jpeg_dedup");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    for name in [
        "IMG_001.NEF",
        "IMG_001.JPG",
        "IMG_002.jpg",
        "IMG_002.cr2",
        "IMG_003.tif",
        "IMG_003.png",
        "IMG_004.png",
        "IMG_004.jpeg",
        "IMG_010.JPG",
        "sky_mask.png",
        "ridge_mask.png",
        "notes.txt",
    ] {
        std::fs::write(tmp.join(name), b"dummy").unwrap();
    }

    let discovered = discover_frames_in_dir(&tmp).unwrap();
    let names: Vec<String> = discovered
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        vec![
            "IMG_001.NEF",
            "IMG_002.cr2",
            "IMG_003.tif",
            "IMG_004.png",
            "IMG_010.JPG"
        ]
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_alignment_failure_skips_unaligned_frame_and_reports_count() {
    use tlstack_core::pipeline::preview_single_window;

    let tmp = std::env::temp_dir().join("tlstack_test_align_skip");
    let _ = std::fs::remove_dir_all(&tmp);
    let in_dir = tmp.join("in");
    let out_dir = tmp.join("out");
    std::fs::create_dir_all(&in_dir).unwrap();

    let syn = generate_synthetic_sequence(&SyntheticSceneConfig {
        width: 240,
        height: 160,
        num_frames: 3,
        num_stars: 90,
        ..Default::default()
    });

    let p0 = in_dir.join("img_001.tif");
    let p1 = in_dir.join("img_002.tif");
    let p2 = in_dir.join("img_003.tif");
    save_image(&syn.frames[0], &p0, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
    save_image(&syn.frames[1], &p1, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
    // Blank frame with 0 stars -> guaranteed alignment failure
    save_image(&LinearImage::new_zeroed(240, 160), &p2, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();

    let mut cfg = StackConfig::default();
    cfg.window_size = 3;
    cfg.stride = 1;
    cfg.edge_handling = EdgeHandling::FullWindowsOnly;
    cfg.input_color = InputColorSpace::Linear;
    cfg.output_gamma = OutputGamma::Linear;
    cfg.stack.mode = StackMode::Mean;

    let mut progress_failures = 0usize;
    let paths = [p0, p1, p2];
    let report = process_sequence(
        &paths,
        &out_dir,
        Some(&syn.ground_truth_mask),
        &[],
        &[],
        &cfg,
        None,
        |prog| {
            progress_failures += prog.alignment_failures;
        },
    )
    .unwrap();

    assert_eq!(report.alignment_failures, 1);
    assert_eq!(progress_failures, 1);

    let prev = preview_single_window(&paths, 1, Some(&syn.ground_truth_mask), &[], &[], &cfg).unwrap();
    assert_eq!(prev.alignment_failures, 1);

    // Ensure the blank unaligned frame did not darken the sky via identity fallback
    let decoded = tlstack_core::io::decode_frame(&report.output_paths[0], InputColorSpace::Linear).unwrap();
    let stacked = match decoded {
        DecodedFrame::LinearRgb(img) => img,
        _ => panic!("Expected RGB TIFF"),
    };
    let mut sky_sum_ref = 0.0f64;
    let mut sky_sum_out = 0.0f64;
    let mut count = 0usize;
    for y in 10..60 {
        for x in 10..230 {
            if syn.ground_truth_mask.get(x, y) >= 0.99 {
                sky_sum_ref += syn.frames[1].get_rgb_f32(x, y)[1] as f64;
                sky_sum_out += stacked.get_rgb_f32(x, y)[1] as f64;
                count += 1;
            }
        }
    }
    let mean_ref = sky_sum_ref / count as f64;
    let mean_out = sky_sum_out / count as f64;
    assert!(
        mean_out > mean_ref * 0.85,
        "Blank unaligned frame must be excluded rather than darkening sky: ref={mean_ref:.4}, out={mean_out:.4}"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_calibration_master_type_mismatch_returns_invalid_config() {
    use tlstack_core::calibration::calibrate_bayer;
    use tlstack_core::image_buf::{BayerImage, CfaPattern};
    use tlstack_core::TlError;

    let make_bayer = || BayerImage {
        width: 16,
        height: 16,
        cfa: CfaPattern::Rggb,
        data: vec![1000.0; 256],
        black_levels: [100.0; 4],
        white_levels: [16383.0; 4],
        wb_multipliers: [1.0; 3],
        cam_to_srgb: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
    };
    let make_rgb = || LinearImage::new_zeroed(16, 16);

    // Mixed Bayer + RGB inside build_master_dark / build_master_flat
    assert!(matches!(
        build_master_dark(&[DecodedFrame::Bayer(make_bayer()), DecodedFrame::LinearRgb(make_rgb())]),
        Err(TlError::InvalidConfig(_))
    ));
    assert!(matches!(
        build_master_flat(&[DecodedFrame::LinearRgb(make_rgb()), DecodedFrame::Bayer(make_bayer())]),
        Err(TlError::InvalidConfig(_))
    ));

    let md_rgb = build_master_dark(&[DecodedFrame::LinearRgb(make_rgb())]).unwrap();
    let mf_rgb = build_master_flat(&[DecodedFrame::LinearRgb(make_rgb())]).unwrap();
    let md_bayer = build_master_dark(&[DecodedFrame::Bayer(make_bayer())]).unwrap();
    let mf_bayer = build_master_flat(&[DecodedFrame::Bayer(make_bayer())]).unwrap();

    let mut bayer = make_bayer();
    assert!(matches!(
        calibrate_bayer(&mut bayer, Some(&md_rgb), None, None),
        Err(TlError::InvalidConfig(_))
    ));
    assert!(matches!(
        calibrate_bayer(&mut bayer, None, Some(&mf_rgb), None),
        Err(TlError::InvalidConfig(_))
    ));

    let mut rgb = make_rgb();
    assert!(matches!(
        calibrate_rgb(&mut rgb, Some(&md_bayer), None, None),
        Err(TlError::InvalidConfig(_))
    ));
    assert!(matches!(
        calibrate_rgb(&mut rgb, None, Some(&mf_bayer), None),
        Err(TlError::InvalidConfig(_))
    ));
}

#[test]
fn test_no_outputs_enabled_returns_invalid_config() {
    use tlstack_core::TlError;

    let tmp = std::env::temp_dir().join("tlstack_test_no_output");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    let p0 = tmp.join("a.tif");
    let p1 = tmp.join("b.tif");
    save_image(&LinearImage::new_zeroed(32, 32), &p0, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
    save_image(&LinearImage::new_zeroed(32, 32), &p1, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();

    let mut cfg = StackConfig::default();
    cfg.window_size = 2;
    cfg.write_sequence = false;
    cfg.video_export = None;

    let err = process_sequence(&[p0, p1], &tmp.join("out"), None, &[], &[], &cfg, None, |_| {})
        .unwrap_err();
    assert!(
        matches!(err, TlError::InvalidConfig(_)),
        "Expected InvalidConfig when both write_sequence and video_export are disabled, got {err:?}"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_ffmpeg_video_export_creates_dir_bt709_and_error_detail() {
    use std::process::Command;
    use tlstack_core::io::{FfmpegVideoWriter, VideoCodec};
    use tlstack_core::pipeline::VideoExportConfig;
    use tlstack_core::TlError;

    if Command::new("ffmpeg").arg("-version").output().is_err() {
        eprintln!("Skipping FFmpeg video export test: ffmpeg binary not found on PATH");
        return;
    }

    let tmp = std::env::temp_dir().join("tlstack_test_ffmpeg_pkg1");
    let _ = std::fs::remove_dir_all(&tmp);
    let in_dir = tmp.join("in");
    std::fs::create_dir_all(&in_dir).unwrap();

    let syn = generate_synthetic_sequence(&SyntheticSceneConfig {
        width: 160,
        height: 120,
        num_frames: 3,
        num_stars: 60,
        ..Default::default()
    });
    let mut paths = Vec::new();
    for (i, img) in syn.frames.iter().enumerate() {
        let p = in_dir.join(format!("f_{:03}.tif", i + 1));
        save_image(img, &p, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
        paths.push(p);
    }

    let video_path = tmp.join("nested").join("video_out").join("timelapse.mp4");
    let mut cfg = StackConfig::default();
    cfg.window_size = 2;
    cfg.stride = 1;
    cfg.input_color = InputColorSpace::Linear;
    cfg.output_gamma = OutputGamma::Srgb;
    cfg.write_sequence = false;
    cfg.video_export = Some(VideoExportConfig {
        output_path: video_path.clone(),
        fps: 24,
        codec: VideoCodec::H264Mp4,
        resolution: tlstack_core::VideoResolution::Fhd1080p,
        aspect: tlstack_core::VideoAspect::Widescreen16x9,
        fit_mode: tlstack_core::VideoFitMode::Crop,
        quality: tlstack_core::VideoQuality::Balanced,
    });

    let report = process_sequence(&paths, &tmp.join("unused"), None, &[], &[], &cfg, None, |_| {})
        .unwrap();
    assert_eq!(report.output_frames, 2);
    assert!(video_path.exists(), "Expected video file at {}", video_path.display());
    assert!(
        std::fs::metadata(&video_path).unwrap().len() > 500,
        "Expected non-empty MP4 file"
    );

    if let Ok(probe) = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=color_space,color_primaries,color_transfer",
            "-of",
            "default=noprint_wrappers=1",
        ])
        .arg(&video_path)
        .output()
    {
        if probe.status.success() {
            let txt = String::from_utf8_lossy(&probe.stdout);
            assert!(
                txt.contains("color_space=bt709") && txt.contains("color_primaries=bt709"),
                "Expected bt709 color metadata in ffprobe output, got:\n{txt}"
            );
        }
    }

    // Passing a directory as output_path makes ffmpeg fail; error must contain ffmpeg detail
    let existing_dir = tmp.join("dir_as_file");
    std::fs::create_dir_all(&existing_dir).unwrap();
    let mut writer = FfmpegVideoWriter::spawn(
        &existing_dir,
        64,
        64,
        24,
        VideoCodec::H264Mp4,
        OutputGamma::Srgb,
        0.0,
    )
    .unwrap();
    let frame = LinearImage::new_zeroed(64, 64);
    let err = match writer.write_frame(&frame) {
        Ok(()) => writer.finish().unwrap_err(),
        Err(e) => e,
    };
    match err {
        TlError::Ffmpeg(msg) => {
            assert!(
                msg.contains("ffmpeg") || msg.contains("Is a directory") || msg.contains("Error"),
                "Expected meaningful FFmpeg error message, got: {msg}"
            );
        }
        other => panic!("Expected TlError::Ffmpeg, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_streaming_calibration_masters_reject_outliers_and_match_accuracy() {
    use tlstack_core::calibration::{build_master_dark_from_paths, build_master_flat_from_paths};

    let tmp = std::env::temp_dir().join("tlstack_test_streaming_masters");
    let _ = std::fs::remove_dir_all(&tmp);
    let dark_dir = tmp.join("darks");
    let flat_dir = tmp.join("flats");
    std::fs::create_dir_all(&dark_dir).unwrap();
    std::fs::create_dir_all(&flat_dir).unwrap();

    let (w, h) = (64u32, 64u32);
    let mut dark_paths = Vec::new();
    let mut flat_paths = Vec::new();

    for i in 0..5 {
        let mut d = LinearImage::new_zeroed(w, h);
        let mut f = LinearImage::new_zeroed(w, h);
        for y in 0..h {
            for x in 0..w {
                let dx = (x as f32 - 32.0) / 32.0;
                let dy = (y as f32 - 32.0) / 32.0;
                let vig = (1.0 - 0.25 * (dx * dx + dy * dy)).clamp(0.4, 1.0);
                d.set_rgb_f32(x, y, [0.05, 0.05, 0.05]);
                f.set_rgb_f32(x, y, [0.6 * vig, 0.6 * vig, 0.6 * vig]);
            }
        }
        // Inject massive cosmic-ray/outlier spike in 1 of the 5 frames
        if i == 2 {
            d.set_rgb_f32(16, 16, [0.95, 0.95, 0.95]);
        }
        if i == 3 {
            f.set_rgb_f32(16, 16, [0.99, 0.99, 0.99]);
        }
        let dp = dark_dir.join(format!("dark_{i}.tif"));
        let fp = flat_dir.join(format!("flat_{i}.tif"));
        save_image(&d, &dp, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
        save_image(&f, &fp, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
        dark_paths.push(dp);
        flat_paths.push(fp);
    }

    let md = build_master_dark_from_paths(&dark_paths, InputColorSpace::Linear).unwrap();
    let mf = build_master_flat_from_paths(&flat_paths, InputColorSpace::Linear).unwrap();

    let mut light = LinearImage::new_zeroed(w, h);
    for y in 0..h {
        for x in 0..w {
            let dx = (x as f32 - 32.0) / 32.0;
            let dy = (y as f32 - 32.0) / 32.0;
            let vig = (1.0 - 0.25 * (dx * dx + dy * dy)).clamp(0.4, 1.0);
            let sig = 0.20 * vig + 0.05;
            light.set_rgb_f32(x, y, [sig, sig, sig]);
        }
    }
    calibrate_rgb(&mut light, Some(&md), Some(&mf), None).unwrap();

    let center = light.get_rgb_f32(32, 32)[0];
    let corner = light.get_rgb_f32(4, 4)[0];
    let outlier_spot = light.get_rgb_f32(16, 16)[0];
    assert!(
        (center - corner).abs() < 0.015,
        "Streaming flat should remove vignetting cleanly: center={center:.4}, corner={corner:.4}"
    );
    assert!(
        (outlier_spot - center).abs() < 0.015,
        "Streaming min/max exclusion should reject calibration frame outliers: spot={outlier_spot:.4}, center={center:.4}"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_bayer_dark_subtraction_preserves_negative_noise_without_bias() {
    use tlstack_core::calibration::calibrate_bayer;
    use tlstack_core::image_buf::{BayerImage, CfaPattern};

    let (w, h) = (32u32, 32u32);
    let make_bayer = |fill: &dyn Fn(u32, u32) -> f32| -> BayerImage {
        let mut data = vec![0.0f32; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                data[(y * w + x) as usize] = fill(x, y);
            }
        }
        BayerImage {
            width: w,
            height: h,
            cfa: CfaPattern::Rggb,
            data,
            black_levels: [512.0; 4],
            white_levels: [16383.0; 4],
            wb_multipliers: [1.0, 1.0, 1.0],
            cam_to_srgb: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        }
    };

    let dark = make_bayer(&|_, _| 512.0);
    // Symmetric zero-mean noise around dark level (+20 and -20)
    let mut light = make_bayer(&|x, y| if (x + y) % 2 == 0 { 532.0 } else { 492.0 });
    let md = build_master_dark(&[DecodedFrame::Bayer(dark)]).unwrap();
    calibrate_bayer(&mut light, Some(&md), None, None).unwrap();

    let has_negative = light.data.iter().any(|&v| v < 0.0);
    let mean: f64 = light.data.iter().map(|&v| v as f64).sum::<f64>() / light.data.len() as f64;
    assert!(
        has_negative,
        "Dark subtraction should preserve signed negative read-noise fluctuations in f32"
    );
    assert!(
        mean.abs() < 1e-3,
        "Zero-mean noise after dark subtraction must stay unbiased (expected ~0, got {mean:.4})"
    );
}

#[test]
fn test_demosaic_saturated_star_core_stays_neutral_white() {
    use tlstack_core::demosaic::demosaic_bayer;
    use tlstack_core::image_buf::{BayerImage, CfaPattern};

    let (w, h) = (32u32, 32u32);
    let mut data = vec![1000.0f32; (w * h) as usize];
    // Saturate a 5x5 star core in the center to white_level
    for y in 14..=18 {
        for x in 14..=18 {
            data[(y * w + x) as usize] = 16383.0;
        }
    }
    let bayer = BayerImage {
        width: w,
        height: h,
        cfa: CfaPattern::Rggb,
        data,
        black_levels: [512.0; 4],
        white_levels: [16383.0; 4],
        // Strong R & B white-balance gains that previously pushed R and B above G on clipped pixels -> magenta cast
        wb_multipliers: [2.1, 1.0, 1.7],
        cam_to_srgb: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
    };

    let rgb = demosaic_bayer(&bayer);
    let core = rgb.get_rgb_f32(16, 16);
    assert!(
        core[0] > 0.98 && core[1] > 0.98 && core[2] > 0.98,
        "Saturated star core must clip to neutral white (1,1,1), got {:?}",
        core
    );
    assert!(
        (core[0] - core[1]).abs() < 0.01 && (core[2] - core[1]).abs() < 0.01,
        "Saturated star core must not exhibit magenta color cast, got {:?}",
        core
    );
}

#[test]
fn test_preview_with_cached_masters_matches_direct_preview() {
    use tlstack_core::pipeline::{
        build_calibration_masters, preview_single_window, preview_single_window_with_masters,
    };

    let tmp = std::env::temp_dir().join("tlstack_test_preview_cached_masters");
    let _ = std::fs::remove_dir_all(&tmp);
    let in_dir = tmp.join("in");
    let dark_dir = tmp.join("darks");
    std::fs::create_dir_all(&in_dir).unwrap();
    std::fs::create_dir_all(&dark_dir).unwrap();

    let syn = generate_synthetic_sequence(&SyntheticSceneConfig {
        width: 160,
        height: 120,
        num_frames: 3,
        num_stars: 70,
        ..Default::default()
    });
    let mut paths = Vec::new();
    for (i, img) in syn.frames.iter().enumerate() {
        let p = in_dir.join(format!("img_{i}.tif"));
        save_image(img, &p, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
        paths.push(p);
    }
    let dark_path = dark_dir.join("dark_0.tif");
    save_image(
        &LinearImage::new_zeroed(160, 120),
        &dark_path,
        OutputFormat::Tiff16,
        OutputGamma::Linear,
        0.0,
    )
    .unwrap();

    let mut cfg = StackConfig::default();
    cfg.window_size = 3;
    cfg.input_color = InputColorSpace::Linear;

    let direct = preview_single_window(
        &paths,
        1,
        Some(&syn.ground_truth_mask),
        std::slice::from_ref(&dark_path),
        &[],
        &cfg,
    )
    .unwrap();
    let (md, mf) = build_calibration_masters(
        std::slice::from_ref(&dark_path),
        &[],
        cfg.input_color,
    )
    .unwrap();
    let cached = preview_single_window_with_masters(
        &paths,
        1,
        Some(&syn.ground_truth_mask),
        md.as_ref(),
        mf.as_ref(),
        &cfg,
    )
    .unwrap();

    assert_eq!(direct.stacked_image.data, cached.stacked_image.data);
    assert_eq!(direct.avg_inliers, cached.avg_inliers);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_preset_toml_roundtrip_and_builtin_presets() {
    use tlstack_core::{OutputGamma, PresetStackMode, StackPreset, VideoCodec};

    let tmp = std::env::temp_dir().join("tlstack_test_preset_toml");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    let mut custom = StackPreset::default();
    custom.name = "Alpine Milky Way".to_string();
    custom.window_size = 7;
    custom.stride = 2;
    custom.stack_mode = PresetStackMode::KappaSigma;
    custom.kappa = 2.8;
    custom.ground_mode = GroundMode::ReferenceOnly;
    custom.output_gamma = OutputGamma::Rec709;
    custom.enable_video = true;
    custom.video_codec = VideoCodec::ProRes422Hq;
    custom.video_fps = 30;
    custom.video_filename = "alpine_night.mp4".to_string();

    let file_path = tmp.join("sub").join("alpine.toml");
    custom.save_to_file(&file_path).unwrap();
    let reloaded = StackPreset::load_from_file(&file_path).unwrap();
    assert_eq!(custom, reloaded);

    let cfg = reloaded.to_stack_config(Some(&tmp));
    assert_eq!(cfg.window_size, 7);
    assert_eq!(cfg.stride, 2);
    assert_eq!(cfg.stack.ground_mode, GroundMode::ReferenceOnly);
    assert_eq!(cfg.output_gamma, OutputGamma::Rec709);
    let vid = cfg.video_export.expect("video_export should be configured");
    assert_eq!(vid.fps, 30);
    assert_eq!(vid.codec, VideoCodec::ProRes422Hq);
    assert!(vid.output_path.ends_with("alpine_night.mov"));

    for preset in StackPreset::builtin_presets() {
        let toml_text = preset.to_toml_string().unwrap();
        let reparsed = StackPreset::from_toml_str(&toml_text).unwrap();
        assert_eq!(preset, reparsed);
        let resolved = reparsed.to_stack_config(Some(&tmp));
        assert!(resolved.write_sequence || resolved.video_export.is_some());
    }

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_stage_timings_and_process_memory_reported() {
    #[cfg(any(windows, target_os = "linux"))]
    {
        let mem = tlstack_core::process_memory_mb()
            .expect("process_memory_mb should return memory stats on host OS");
        assert!(mem.rss_mb > 0.5 && mem.peak_rss_mb >= mem.rss_mb);
    }

    let tmp = std::env::temp_dir().join("tlstack_test_stage_timings");
    let _ = std::fs::remove_dir_all(&tmp);
    let in_dir = tmp.join("in");
    let out_dir = tmp.join("out");
    std::fs::create_dir_all(&in_dir).unwrap();

    let syn = generate_synthetic_sequence(&SyntheticSceneConfig {
        width: 160,
        height: 120,
        num_frames: 4,
        num_stars: 60,
        ..Default::default()
    });
    let mut paths = Vec::new();
    for (i, img) in syn.frames.iter().enumerate() {
        let p = in_dir.join(format!("frame_{i:02}.tif"));
        save_image(img, &p, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
        paths.push(p);
    }

    let mut cfg = StackConfig::default();
    cfg.window_size = 2;
    cfg.stride = 1;
    cfg.input_color = InputColorSpace::Linear;

    let mut progress_seen = 0usize;
    let report = process_sequence(
        &paths,
        &out_dir,
        Some(&syn.ground_truth_mask),
        &[],
        &[],
        &cfg,
        None,
        |p| {
            if p.completed_outputs > 0 {
                progress_seen += 1;
                assert!(p.frames_per_sec > 0.0);
                #[cfg(any(windows, target_os = "linux"))]
                assert!(p.rss_mb.unwrap_or(0.0) > 0.5);
                assert!(p.eta_secs.is_some());
            }
        },
    )
    .unwrap();

    assert_eq!(progress_seen, 3);
    #[cfg(any(windows, target_os = "linux"))]
    assert!(report.peak_rss_mb.unwrap_or(0.0) > 0.5);
    assert!(report.stage_timings.decode_calibrate_secs > 0.0);
    assert!(report.stage_timings.star_detect_secs > 0.0);
    assert!(report.stage_timings.align_secs > 0.0);
    assert!(report.stage_timings.stack_secs > 0.0);
    assert!(report.stage_timings.write_secs > 0.0);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_output_lut_matches_scalar_transfer_and_zero_copy_linear_tiff() {
    use tlstack_core::decode_frame;
    use tlstack_core::io::apply_output_transfer;

    let tmp = std::env::temp_dir().join("tlstack_test_output_lut");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    let w = 64u32;
    let h = 16u32;
    let mut grad = LinearImage::new_zeroed(w, h);
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) as usize) * 3;
            let base = ((y * w + x) * 64) as u16;
            grad.data[idx] = base;
            grad.data[idx + 1] = base.saturating_add(123);
            grad.data[idx + 2] = base.saturating_add(456);
        }
    }

    // 1. Zero-copy Linear 16-bit TIFF (0 EV) round-trips bit-exact
    let lin_tif = tmp.join("lin.tif");
    save_image(&grad, &lin_tif, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
    let DecodedFrame::LinearRgb(dec_lin) = decode_frame(&lin_tif, InputColorSpace::Linear).unwrap() else {
        panic!("expected LinearRgb");
    };
    assert_eq!(dec_lin.data, grad.data);

    // 2. Non-zero EV with Rec.709 & sRGB on TIFF16 and PNG16 match scalar apply_output_transfer
    let ev = 0.75f32;
    let gain = 2.0f32.powf(ev);
    for (fmt, ext) in [(OutputFormat::Tiff16, "tif"), (OutputFormat::Png16, "png")] {
        for gamma in [OutputGamma::Srgb, OutputGamma::Rec709, OutputGamma::Linear] {
            let p = tmp.join(format!("out_{gamma:?}.{ext}"));
            save_image(&grad, &p, fmt, gamma, ev).unwrap();
            let DecodedFrame::LinearRgb(dec) = decode_frame(&p, InputColorSpace::Linear).unwrap() else {
                panic!("expected LinearRgb");
            };
            for (&src, &got) in grad.data.iter().zip(dec.data.iter()) {
                let expected = float_to_u16(apply_output_transfer(src as f32 / 65535.0, gamma, gain));
                assert!(
                    (got as i32 - expected as i32).abs() <= 1,
                    "{fmt:?} {gamma:?} mismatch: got={got}, expected={expected}"
                );
            }
        }
    }

    // 3. Solid-color JPEG8 (zero DCT high-frequency error) matches scalar 8-bit transfer
    let mut solid = LinearImage::new_zeroed(32, 32);
    for chunk in solid.data.as_chunks_mut::<3>().0 {
        chunk[0] = 16000;
        chunk[1] = 24000;
        chunk[2] = 32000;
    }
    let jpg_path = tmp.join("solid.jpg");
    save_image(&solid, &jpg_path, OutputFormat::Jpeg8, OutputGamma::Srgb, 0.5).unwrap();
    let img8 = image::open(&jpg_path).unwrap().to_rgb8();
    let px = img8.get_pixel(16, 16);
    let gain_jpg = 2.0f32.powf(0.5);
    for c in 0..3 {
        let exp8 = (apply_output_transfer(solid.data[c] as f32 / 65535.0, OutputGamma::Srgb, gain_jpg)
            * 255.0
            + 0.5) as i32;
        assert!(
            (px[c] as i32 - exp8).abs() <= 1,
            "JPEG8 channel {c} mismatch: got={}, expected={exp8}",
            px[c]
        );
    }

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
#[ignore = "Requires local ~596 MB Nikon NEF dataset in tests/TL01; run with -- --ignored"]
fn test_real_nef_tl01_window5_benchmark() {
    use std::path::Path;
    use tlstack_core::io::discover_frames_in_dir;

    let tl01_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("tests")
        .join("TL01");
    let frames = discover_frames_in_dir(&tl01_dir).unwrap();
    assert!(frames.len() >= 6, "Expected >= 6 frames in TL01");
    let sample_frames = &frames[..6];

    let tmp = std::env::temp_dir().join("tlstack_test_real_nef_tl01_w5");
    let _ = std::fs::remove_dir_all(&tmp);
    let out_dir = tmp.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();

    let sky_mask = SkyMask::from_horizon_line(1000, 1000, 800.0, 800.0, 2.0);
    let mut cfg = StackConfig::default();
    cfg.window_size = 5;
    cfg.stride = 1;
    cfg.edge_handling = EdgeHandling::FullWindowsOnly;
    cfg.stack.mode = StackMode::KappaSigma { kappa: 2.5 };
    cfg.stack.ground_mode = GroundMode::WindowStack;
    cfg.output_format = OutputFormat::Tiff16;
    cfg.output_gamma = OutputGamma::Srgb;

    let report = process_sequence(
        sample_frames,
        &out_dir,
        Some(&sky_mask),
        &[],
        &[],
        &cfg,
        None,
        |_| {},
    )
    .unwrap();

    assert_eq!(report.output_frames, 2);
    assert_eq!(report.alignment_failures, 0);
    assert!(
        report.avg_rms_error_px > 0.0 && report.avg_rms_error_px < 1.5,
        "Expected healthy RMS < 1.5px, got {:.3}px",
        report.avg_rms_error_px
    );
    let peak_mb = report.peak_rss_mb.unwrap_or(0.0);
    assert!(peak_mb > 0.0 && peak_mb < 3500.0, "Unexpected peak RAM: {peak_mb:.1} MB");

    let t = report.stage_timings;
    println!(
        "TL01 W=5 benchmark: {} outputs in {:.2}s ({:.2} fps) | avg stars={:.1}, avg RMS={:.2}px | peak_ram={:.0} MB",
        report.output_frames,
        report.elapsed_secs,
        report.output_frames as f64 / report.elapsed_secs.max(1e-6),
        report.avg_matched_stars,
        report.avg_rms_error_px,
        peak_mb
    );
    println!(
        "TL01 W=5 timings: decode+cal={:.2}s | demosaic={:.2}s | stars={:.2}s | align={:.2}s | stack={:.2}s | write={:.2}s",
        t.decode_calibrate_secs, t.demosaic_secs, t.star_detect_secs, t.align_secs, t.stack_secs, t.write_secs
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

fn inject_streak(
    img: &mut LinearImage,
    p0: (f32, f32),
    p1: (f32, f32),
    sigma_w: f32,
    color: [f32; 3],
    tapered_spindle: bool,
    strobe_count: usize,
) {
    let min_x = (p0.0.min(p1.0) - 8.0).max(0.0) as u32;
    let max_x = (p0.0.max(p1.0) + 8.0).min((img.width - 1) as f32) as u32;
    let min_y = (p0.1.min(p1.1) - 8.0).max(0.0) as u32;
    let max_y = (p0.1.max(p1.1) + 8.0).min((img.height - 1) as f32) as u32;
    let abx = p1.0 - p0.0;
    let aby = p1.1 - p0.1;
    let len2 = (abx * abx + aby * aby).max(1.0);

    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let t = (((x as f32 - p0.0) * abx + (y as f32 - p0.1) * aby) / len2).clamp(0.0, 1.0);
            let qx = p0.0 + t * abx;
            let qy = p0.1 + t * aby;
            let d2 = (x as f32 - qx).powi(2) + (y as f32 - qy).powi(2);
            let cross = (-d2 / (2.0 * sigma_w * sigma_w)).exp();
            let along = if strobe_count > 0 {
                let phase = (t * strobe_count as f32 * std::f32::consts::PI).sin().abs();
                0.25 + 0.75 * phase.powi(6)
            } else if tapered_spindle {
                let bell = (t * std::f32::consts::PI).sin().powf(1.4);
                0.08 + 0.92 * bell
            } else {
                1.0
            };
            let add = cross * along;
            if add > 1e-4 {
                let cur = img.get_rgb_f32(x, y);
                img.set_rgb_f32(
                    x,
                    y,
                    [
                        (cur[0] + color[0] * add).min(1.0),
                        (cur[1] + color[1] * add).min(1.0),
                        (cur[2] + color[2] * add).min(1.0),
                    ],
                );
            }
        }
    }
}

#[test]
fn test_meteor_detection_and_layered_tiff_e2e() {
    use tlstack_core::layered_tiff::parse_layered_tiff_tag37724;
    use tlstack_core::meteor::{MeteorCoordMode, MeteorExportConfig, MeteorSensitivity};

    let tmp = std::env::temp_dir().join(format!("tlstack_meteor_e2e_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let in_dir = tmp.join("in");
    let out_dir = tmp.join("out");
    std::fs::create_dir_all(&in_dir).unwrap();

    let syn_cfg = SyntheticSceneConfig {
        width: 640,
        height: 400,
        num_frames: 7,
        rotation_per_frame_rad: 0.01,
        radial_distortion_k1: -0.10,
        noise_sigma: 0.015,
        num_stars: 150,
        satellite_frame: None,
        num_hot_pixels: 25,
    };
    let mut seq = generate_synthetic_sequence(&syn_cfg);

    // Frame 1: crisp single-frame meteor (spindle profile, green-white tail)
    inject_streak(
        &mut seq.frames[1],
        (130.0, 60.0),
        (285.0, 145.0),
        1.5,
        [0.72, 0.92, 0.78],
        true,
        0,
    );

    // Frame 2: single bright 2x2 cosmic ray dot (should NOT trigger a linear trail layer)
    for dy in 0..2 {
        for dx in 0..2 {
            seq.frames[2].set_rgb_f32(420 + dx, 95 + dy, [0.98, 0.98, 0.98]);
        }
    }

    // Frames 3, 4, 5: collinearly moving strobe airplane across 3 consecutive frames
    inject_streak(
        &mut seq.frames[3],
        (60.0, 110.0),
        (170.0, 122.0),
        1.7,
        [0.85, 0.75, 0.70],
        false,
        4,
    );
    inject_streak(
        &mut seq.frames[4],
        (185.0, 124.0),
        (295.0, 136.0),
        1.7,
        [0.85, 0.75, 0.70],
        false,
        4,
    );
    inject_streak(
        &mut seq.frames[5],
        (310.0, 138.0),
        (420.0, 150.0),
        1.7,
        [0.85, 0.75, 0.70],
        false,
        4,
    );

    let mut frame_paths = Vec::new();
    for (i, img) in seq.frames.iter().enumerate() {
        let p = in_dir.join(format!("frame_{:04}.tif", i + 1));
        save_image(img, &p, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
        frame_paths.push(p);
    }

    let meteor_tiff_path = out_dir.join("meteors_layers.tif");
    let mut cfg = StackConfig::default();
    cfg.window_size = 3;
    cfg.stride = 1;
    cfg.edge_handling = EdgeHandling::FullWindowsOnly;
    cfg.input_color = InputColorSpace::Linear;
    cfg.output_gamma = OutputGamma::Srgb;
    cfg.meteor_export = Some(MeteorExportConfig {
        output_path: meteor_tiff_path.clone(),
        sensitivity: MeteorSensitivity::Medium,
        coord_mode: MeteorCoordMode::Original,
    });

    let report = process_sequence(
        &frame_paths,
        &out_dir,
        Some(&seq.ground_truth_mask),
        &[],
        &[],
        &cfg,
        None,
        |_| {},
    )
    .unwrap();

    let mr = report.meteor_report.expect("meteor report missing");
    assert_eq!(mr.scanned_frames, 7);
    assert_eq!(mr.meteor_count, 1, "Expected 1 meteor, got {:?}", mr);
    assert!(
        mr.plane_count >= 2,
        "Expected continuing strobe airplane tagged as Plane?, got {:?}",
        mr
    );
    assert_eq!(mr.layers_written, 4, "Expected exactly 4 frames with trails (1 meteor + 3 airplane)");
    assert!(meteor_tiff_path.exists());

    // Open with standard `tiff` decoder AND inspect Tag 37724 Lr16 layers
    {
        let f = std::fs::File::open(&meteor_tiff_path).unwrap();
        let mut dec = tiff::decoder::Decoder::new(f).unwrap();
        assert_eq!(dec.dimensions().unwrap(), (640, 400));
    }
    let raw = std::fs::read(&meteor_tiff_path).unwrap();
    let parsed = parse_layered_tiff_tag37724(&raw).unwrap();
    assert_eq!(parsed.len(), 4);
    assert!(parsed.iter().all(|l| l.visible), "All layers must start visible (eye icon ON)");
    assert!(parsed.iter().any(|l| l.name == "[Meteor] frame_0002"));
    assert!(parsed.iter().any(|l| l.name == "[Plane?] frame_0004"));
    assert!(parsed.iter().any(|l| l.name == "[Plane?] frame_0005"));
    assert!(parsed.iter().any(|l| l.name == "[Plane?] frame_0006"));
    // Clean frames (0, 2, 6 -> frame_0001, frame_0003, frame_0007) must NOT have layers
    assert!(!parsed.iter().any(|l| l.name.contains("frame_0001")));
    assert!(!parsed.iter().any(|l| l.name.contains("frame_0003")));
    assert!(!parsed.iter().any(|l| l.name.contains("frame_0007")));

    // Rotated export: the layered TIFF must share the oriented canvas of the stacked frames.
    let rot_dir = tmp.join("out_rot");
    let rot_tiff = rot_dir.join("meteors_layers.tif");
    let mut rot_cfg = cfg.clone();
    rot_cfg.orientation.rotate_cw();
    rot_cfg.meteor_export.as_mut().unwrap().output_path = rot_tiff.clone();
    let rot_report = process_sequence(
        &frame_paths,
        &rot_dir,
        Some(&seq.ground_truth_mask),
        &[],
        &[],
        &rot_cfg,
        None,
        |_| {},
    )
    .unwrap();
    let rot_mr = rot_report.meteor_report.expect("meteor report missing");
    assert_eq!(rot_mr.layers_written, 4);
    {
        let f = std::fs::File::open(&rot_tiff).unwrap();
        let mut dec = tiff::decoder::Decoder::new(f).unwrap();
        assert_eq!(dec.dimensions().unwrap(), (400, 640));
        let f = std::fs::File::open(&rot_report.output_paths[0]).unwrap();
        let mut dec = tiff::decoder::Decoder::new(f).unwrap();
        assert_eq!(dec.dimensions().unwrap(), (400, 640));
    }
    let rot_parsed = parse_layered_tiff_tag37724(&std::fs::read(&rot_tiff).unwrap()).unwrap();
    assert_eq!(rot_parsed.len(), 4);

    // Cropped export: the layers share the cropped canvas, and the search still sees everything.
    let run_crop = |name: &str, rect: tlstack_core::CropRect| {
        let dir = tmp.join(name);
        let mut c = rot_cfg.clone();
        c.crop.rect = Some(tlstack_core::CropRect::from_view(rect, c.orientation));
        c.meteor_export.as_mut().unwrap().output_path = dir.join("m.tif");
        let mask = Some(&seq.ground_truth_mask);
        let rep = process_sequence(&frame_paths, &dir, mask, &[], &[], &c, None, |_| {}).unwrap();
        (rep.meteor_report.unwrap(), dir.join("m.tif"))
    };
    let meteor = rot_parsed.iter().find(|l| l.name == "[Meteor] frame_0002").unwrap();
    // The turned canvas is 400 x 640. This part starts 20 px right of the left end of the meteor.
    let part = tlstack_core::PxRect { x: meteor.left + 20, y: meteor.top - 10, w: 100, h: 200 };
    let (fw, fh) = (400.0, 640.0);
    let rect = tlstack_core::CropRect {
        x: part.x as f32 / fw,
        y: part.y as f32 / fh,
        w: part.w as f32 / fw,
        h: part.h as f32 / fh,
    };
    let (crop_mr, crop_tiff) = run_crop("out_crop", rect);
    assert_eq!((crop_mr.meteor_count, crop_mr.plane_count), (mr.meteor_count, mr.plane_count));
    let mut dec = tiff::decoder::Decoder::new(std::fs::File::open(&crop_tiff).unwrap()).unwrap();
    assert_eq!(dec.dimensions().unwrap(), (100, 200));
    let crop_parsed = parse_layered_tiff_tag37724(&std::fs::read(&crop_tiff).unwrap()).unwrap();
    let cut = crop_parsed.iter().find(|l| l.name == meteor.name).unwrap();
    assert!(cut.top >= 10 && cut.left + cut.width <= 100, "{} {} {}", cut.left, cut.top, cut.width);
    for y in 0..cut.height {
        for x in 0..cut.width {
            let at = ((y * cut.width + x) * 4) as usize;
            let (ox, oy) = (part.x + cut.left + x - meteor.left, part.y + cut.top + y - meteor.top);
            let from = ((oy * meteor.width + ox) * 4) as usize;
            assert_eq!(cut.rgba16[at..at + 4], meteor.rgba16[from..from + 4], "({x}, {y})");
        }
    }
    // Away from every trail nothing is written, but the count stays.
    let corner = tlstack_core::CropRect { x: 0.0, y: 0.84, w: 0.17, h: 0.16 };
    let (none, no_tiff) = run_crop("out_crop_none", corner);
    assert_eq!((none.meteor_count, none.layers_written, none.output_path.is_none()), (1, 0, true));
    assert!(!no_tiff.exists());

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_meteor_radiant_reference_alignment() {
    use tlstack_core::layered_tiff::parse_layered_tiff_tag37724;
    use tlstack_core::meteor::{MeteorCoordMode, MeteorExportConfig, MeteorSensitivity};

    let tmp = std::env::temp_dir().join(format!("tlstack_meteor_radiant_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let in_dir = tmp.join("in");
    let out_dir = tmp.join("out");
    std::fs::create_dir_all(&in_dir).unwrap();

    let syn_cfg = SyntheticSceneConfig {
        width: 560,
        height: 360,
        num_frames: 5,
        rotation_per_frame_rad: 0.035,
        radial_distortion_k1: 0.0,
        noise_sigma: 0.012,
        num_stars: 170,
        satellite_frame: None,
        num_hot_pixels: 0,
    };
    let mut seq = generate_synthetic_sequence(&syn_cfg);

    // Meteor in frame 4 (significant rotation relative to frame 0)
    let p0 = (220.0, 90.0);
    let p1 = (340.0, 160.0);
    inject_streak(&mut seq.frames[4], p0, p1, 1.5, [0.85, 0.95, 0.85], true, 0);

    let stars_0 = detect_stars(&seq.frames[0], Some(&seq.ground_truth_mask), &StarDetectConfig::default());
    let stars_4 = detect_stars(&seq.frames[4], Some(&seq.ground_truth_mask), &StarDetectConfig::default());
    let tf_4_to_0 = align_stars(&stars_4, &stars_0, 560, 360, &AlignConfig::default()).unwrap();
    // Forward-map meteor midpoint from frame 4 coordinates into frame 0 coordinates
    let mid4 = (0.5 * (p0.0 + p1.0), 0.5 * (p0.1 + p1.1));
    let expected_mid0 = tf_4_to_0.map_point(mid4.0, mid4.1);

    let mut frame_paths = Vec::new();
    for (i, img) in seq.frames.iter().enumerate() {
        let p = in_dir.join(format!("sky_{:03}.tif", i + 1));
        save_image(img, &p, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
        frame_paths.push(p);
    }

    let meteor_tiff_path = out_dir.join("radiant_meteors.tif");
    let mut cfg = StackConfig::default();
    cfg.window_size = 3;
    cfg.write_sequence = false; // Meteor-Only mode!
    cfg.video_export = None;
    cfg.input_color = InputColorSpace::Linear;
    cfg.meteor_export = Some(MeteorExportConfig {
        output_path: meteor_tiff_path.clone(),
        sensitivity: MeteorSensitivity::Medium,
        coord_mode: MeteorCoordMode::AlignedToReference {
            ref_frame_index: Some(0),
        },
    });

    let report = process_sequence(
        &frame_paths,
        &out_dir,
        Some(&seq.ground_truth_mask),
        &[],
        &[],
        &cfg,
        None,
        |_| {},
    )
    .unwrap();

    assert_eq!(report.output_frames, 0, "Meteor-Only mode should write 0 stacked sequence frames");
    assert!(report.output_paths.is_empty());
    let mr = report.meteor_report.expect("meteor report");
    assert_eq!(mr.scanned_frames, 5);
    assert_eq!(mr.layers_written, 1);

    let raw = std::fs::read(&meteor_tiff_path).unwrap();
    let parsed = parse_layered_tiff_tag37724(&raw).unwrap();
    assert_eq!(parsed.len(), 1);
    let layer = &parsed[0];
    assert_eq!(layer.name, "[Meteor] sky_005");

    // Verify bright center of mass of the warped RGBA layer matches expected_mid0 within 2.5 px!
    let mut sum_w = 0.0f64;
    let mut sum_x = 0.0f64;
    let mut sum_y = 0.0f64;
    for dy in 0..layer.height {
        for dx in 0..layer.width {
            let i = ((dy * layer.width + dx) * 4) as usize;
            let a = layer.rgba16[i + 3] as f64 / 65535.0;
            let lum = (layer.rgba16[i] as f64 + layer.rgba16[i + 1] as f64 + layer.rgba16[i + 2] as f64)
                / (3.0 * 65535.0);
            let w = a * lum;
            if w > 0.05 {
                sum_w += w;
                sum_x += w * (layer.left + dx) as f64;
                sum_y += w * (layer.top + dy) as f64;
            }
        }
    }
    assert!(sum_w > 1.0, "Warped meteor layer should contain bright opaque signal");
    let got_mid0 = ((sum_x / sum_w) as f32, (sum_y / sum_w) as f32);
    let shift_err = (got_mid0.0 - expected_mid0.0).hypot(got_mid0.1 - expected_mid0.1);
    assert!(
        shift_err < 2.5,
        "Radiant-aligned meteor center {:?} deviated {:.2}px from expected {:?}",
        got_mid0,
        shift_err,
        expected_mid0
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_meteor_stride_covers_all_frames() {
    use tlstack_core::meteor::{MeteorCoordMode, MeteorExportConfig, MeteorSensitivity};

    let tmp = std::env::temp_dir().join(format!("tlstack_meteor_stride_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let in_dir = tmp.join("in");
    let out_dir = tmp.join("out");
    std::fs::create_dir_all(&in_dir).unwrap();

    let syn_cfg = SyntheticSceneConfig {
        width: 520,
        height: 340,
        num_frames: 7,
        rotation_per_frame_rad: 0.01,
        radial_distortion_k1: -0.1,
        noise_sigma: 0.014,
        num_stars: 140,
        satellite_frame: None,
        num_hot_pixels: 0,
    };
    let mut seq = generate_synthetic_sequence(&syn_cfg);
    // Inject meteor on frame 3, which is completely skipped by window_size=2, stride=4 ([0..2], [4..6])
    inject_streak(
        &mut seq.frames[3],
        (160.0, 75.0),
        (300.0, 130.0),
        1.5,
        [0.85, 0.95, 0.85],
        true,
        0,
    );

    let mut frame_paths = Vec::new();
    for (i, img) in seq.frames.iter().enumerate() {
        let p = in_dir.join(format!("s_{:03}.tif", i + 1));
        save_image(img, &p, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
        frame_paths.push(p);
    }

    let meteor_tiff_path = out_dir.join("stride_meteors.tif");
    let mut cfg = StackConfig::default();
    cfg.window_size = 2;
    cfg.stride = 4;
    cfg.edge_handling = EdgeHandling::FullWindowsOnly;
    cfg.input_color = InputColorSpace::Linear;
    cfg.meteor_export = Some(MeteorExportConfig {
        output_path: meteor_tiff_path.clone(),
        sensitivity: MeteorSensitivity::Medium,
        coord_mode: MeteorCoordMode::Original,
    });

    let report = process_sequence(
        &frame_paths,
        &out_dir,
        Some(&seq.ground_truth_mask),
        &[],
        &[],
        &cfg,
        None,
        |_| {},
    )
    .unwrap();

    assert_eq!(report.output_frames, 2);
    let mr = report.meteor_report.expect("meteor report");
    assert_eq!(mr.scanned_frames, 7, "Every input frame must be scanned even with stride > window");
    assert_eq!(mr.layers_written, 1);
    assert_eq!(mr.meteor_count, 1);
    assert!(meteor_tiff_path.exists());

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_meteor_stride_catchup_and_unaligned_frames_stay_bounded() {
    use tlstack_core::layered_tiff::parse_layered_tiff_tag37724;
    use tlstack_core::meteor::{MeteorCoordMode, MeteorExportConfig, MeteorSensitivity};

    let tmp = std::env::temp_dir().join(format!("tlstack_meteor_m1_m3_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let in_dir = tmp.join("in");
    let out_dir = tmp.join("out");
    std::fs::create_dir_all(&in_dir).unwrap();

    let syn_cfg = SyntheticSceneConfig {
        width: 520,
        height: 340,
        num_frames: 12,
        rotation_per_frame_rad: 0.008,
        radial_distortion_k1: -0.08,
        noise_sigma: 0.012,
        num_stars: 140,
        satellite_frame: None,
        num_hot_pixels: 0,
    };
    let mut seq = generate_synthetic_sequence(&syn_cfg);
    // Replace frame 4 with an unalignable blank cloudy frame
    seq.frames[4] = LinearImage::new_zeroed(520, 340);
    // Inject a full-frame diagonal meteor on skipped frame 7
    inject_streak(
        &mut seq.frames[7],
        (40.0, 20.0),
        (460.0, 210.0),
        1.5,
        [0.85, 0.95, 0.88],
        true,
        0,
    );

    let mut frame_paths = Vec::new();
    for (i, img) in seq.frames.iter().enumerate() {
        let p = in_dir.join(format!("c_{:03}.tif", i + 1));
        save_image(img, &p, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
        frame_paths.push(p);
    }

    let meteor_tiff_path = out_dir.join("m1_m3_check.tif");
    let mut cfg = StackConfig::default();
    cfg.window_size = 2;
    cfg.stride = 5;
    cfg.edge_handling = EdgeHandling::FullWindowsOnly;
    cfg.input_color = InputColorSpace::Linear;
    cfg.meteor_export = Some(MeteorExportConfig {
        output_path: meteor_tiff_path.clone(),
        sensitivity: MeteorSensitivity::Medium,
        coord_mode: MeteorCoordMode::Original,
    });

    let report = process_sequence(
        &frame_paths,
        &out_dir,
        Some(&seq.ground_truth_mask),
        &[],
        &[],
        &cfg,
        None,
        |_| {},
    )
    .unwrap();

    let mr = report.meteor_report.expect("meteor report");
    assert_eq!(mr.layers_written, 1, "Diagonal meteor on skipped frame 7 should produce 1 layer");
    let raw = std::fs::read(&meteor_tiff_path).unwrap();
    let parsed = parse_layered_tiff_tag37724(&raw).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].name, "[Meteor] c_008");
    assert!(parsed[0].visible);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_faz1_orientation_watermark_non_destructive_and_meteor_only_guard() {
    use tlstack_core::{
        decode_frame, ComputeSettings, MeteorCoordMode, MeteorExportConfig, MeteorSensitivity,
        Orientation, PerformanceProfile, WatermarkAnchor, WatermarkConfig,
    };

    let tmp = std::env::temp_dir().join("tlstack_test_faz1_e2e");
    let _ = std::fs::remove_dir_all(&tmp);
    let in_dir = tmp.join("in");
    let out_dir = tmp.join("out");
    std::fs::create_dir_all(&in_dir).unwrap();
    std::fs::create_dir_all(&out_dir).unwrap();

    // 1. Write 3 small dark 160x100 TIFF frames and record exact bytes + mtime
    let mut frame_paths = Vec::new();
    let mut orig_snapshots = Vec::new();
    for i in 0..3 {
        let mut img = LinearImage::new_zeroed(160, 100);
        for y in 0..20 {
            for x in 0..30 {
                let idx = ((y * img.width + x) * 3) as usize;
                img.data[idx] = 10000;
                img.data[idx + 1] = 15000;
                img.data[idx + 2] = 20000;
            }
        }
        let p = in_dir.join(format!("f_{i:03}.tif"));
        save_image(&img, &p, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
        let bytes = std::fs::read(&p).unwrap();
        let mtime = std::fs::metadata(&p).unwrap().modified().unwrap();
        orig_snapshots.push((bytes, mtime));
        frame_paths.push(p);
    }

    // 2. Create a pure-white 20x10 RGBA PNG watermark (100% opaque)
    let wm_path = tmp.join("logo.png");
    let wm_img = image::RgbaImage::from_pixel(20, 10, image::Rgba([255, 255, 255, 255]));
    wm_img.save(&wm_path).unwrap();

    // 3. Run pipeline with Rotate 90° CW + BottomRight Watermark + Eco profile (window=1)
    let mut orient = Orientation::IDENTITY;
    orient.rotate_cw();
    let mut cfg = StackConfig::default();
    cfg.window_size = 1;
    cfg.stride = 1;
    cfg.input_color = InputColorSpace::Linear;
    cfg.output_gamma = OutputGamma::Srgb;
    cfg.output_format = OutputFormat::Tiff16;
    cfg.orientation = orient;
    cfg.watermark = WatermarkConfig {
        enabled: true,
        image_path: Some(wm_path),
        scale_pct: 20.0,
        anchor: WatermarkAnchor::BottomRight,
        offset_x_pct: 0.0,
        offset_y_pct: 0.0,
        opacity: 0.5,
    };
    cfg.compute = ComputeSettings {
        profile: PerformanceProfile::Eco,
        manual_threads: Some(2),
        ..Default::default()
    };

    let report = process_sequence(
        &frame_paths,
        &out_dir,
        None,
        &[],
        &[],
        &cfg,
        None,
        |_| {},
    )
    .unwrap();
    assert_eq!(report.output_frames, 3);

    // Verify source files are 100% untouched (identical bytes and mtime)
    for (p, (orig_bytes, orig_mtime)) in frame_paths.iter().zip(orig_snapshots.iter()) {
        assert_eq!(std::fs::read(p).unwrap(), *orig_bytes);
        assert_eq!(std::fs::metadata(p).unwrap().modified().unwrap(), *orig_mtime);
    }

    // Verify rotated output dimensions (160x100 -> 100x160) and watermark presence at bottom-right
    let out_dec = decode_frame(&report.output_paths[0], InputColorSpace::Linear).unwrap();
    let DecodedFrame::LinearRgb(out_img) = out_dec else {
        panic!("expected LinearRgb");
    };
    assert_eq!((out_img.width, out_img.height), (100, 160));
    let br_idx = ((159 * out_img.width + 99) * 3) as usize;
    assert!(
        out_img.data[br_idx] > 28000 && out_img.data[br_idx] < 38000,
        "expected ~50% watermark in bottom-right corner, got {}",
        out_img.data[br_idx]
    );
    let bl_idx = (159 * out_img.width * 3) as usize;
    assert_eq!(out_img.data[bl_idx], 0);

    // 4. Meteor-only mode must NOT fail when watermark points to a missing/broken file
    let mut meteor_cfg = StackConfig::default();
    meteor_cfg.window_size = 2;
    meteor_cfg.write_sequence = false;
    meteor_cfg.video_export = None;
    meteor_cfg.input_color = InputColorSpace::Linear;
    meteor_cfg.watermark.enabled = true;
    meteor_cfg.watermark.image_path = Some(tmp.join("does_not_exist.png"));
    meteor_cfg.meteor_export = Some(MeteorExportConfig {
        output_path: out_dir.join("meteor_only_check.tif"),
        sensitivity: MeteorSensitivity::Medium,
        coord_mode: MeteorCoordMode::Original,
    });
    let meteor_rep = process_sequence(
        &frame_paths,
        &out_dir,
        None,
        &[],
        &[],
        &meteor_cfg,
        None,
        |_| {},
    )
    .unwrap();
    assert_eq!(meteor_rep.output_frames, 0);
    assert!(meteor_rep.meteor_report.is_some());

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_scaled_radius_feather_band_ratio_proxy_vs_full_res() {
    use tlstack_core::{prepare_mask, StackPreset};

    // Sharp horizon step mask at y = 50%
    let base_mask = SkyMask::from_horizon_line(1200, 800, 400.0, 400.0, 0.0);
    let mut cfg = StackConfig::default();
    cfg.stack.ground_mode = GroundMode::WindowStack;
    cfg.mask_feather_px = 16.0;

    let proxy_mask = prepare_mask(Some(&base_mask), 1200, 800, &cfg).unwrap();
    let full_mask = prepare_mask(Some(&base_mask), 6000, 4000, &cfg).unwrap();

    // Measure vertical transition band width (alpha in (0.05, 0.95)) at center column
    let measure_band = |m: &SkyMask| -> usize {
        let cx = (m.width / 2) as usize;
        let mut count = 0usize;
        for y in 0..m.height as usize {
            let a = m.alpha[y * m.width as usize + cx];
            if a > 0.05 && a < 0.95 {
                count += 1;
            }
        }
        count
    };
    let proxy_band = measure_band(&proxy_mask);
    let full_band = measure_band(&full_mask);
    assert!(proxy_band >= 6, "expected visible proxy feather band, got {proxy_band}");
    let expected_full = proxy_band * 5;
    assert!(
        full_band.abs_diff(expected_full) <= 5,
        "6000x4000 feather band ({full_band} px) should be ~5x 1200x800 band ({proxy_band} px -> {expected_full} px)"
    );

    // Legacy TOML preset round-trips mask_feather_px identically
    let legacy = StackPreset::from_toml_str("name = \"Old\"\nmask_feather_px = 14.5\n").unwrap();
    assert!((legacy.mask_feather_px - 14.5).abs() < 1e-5);
    let reparsed = StackPreset::from_toml_str(&legacy.to_toml_string().unwrap()).unwrap();
    assert!((reparsed.mask_feather_px - 14.5).abs() < 1e-5);
}

#[test]
fn test_linear_tiff16_watermark_linearizes_mid_gray_and_proxy_matches_full_res() {
    use tlstack_core::{
        composite_watermark_u16_rgb, decode_frame, save_image_with_watermark, LoadedWatermark,
        WatermarkAnchor, WatermarkConfig,
    };

    let tmp = std::env::temp_dir().join("tlstack_test_wm_linear_parity");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    // 1. Issue #5 acceptance: 100% opaque mid-gray (sRGB 128) watermark on Linear Tiff16
    let gray_wm = LoadedWatermark::from_rgba8(16, 16, [128, 128, 128, 255].repeat(256));
    let wm_cfg = WatermarkConfig {
        enabled: true,
        image_path: Some(tmp.join("gray.png")),
        scale_pct: 50.0,
        anchor: WatermarkAnchor::Center,
        offset_x_pct: 0.0,
        offset_y_pct: 0.0,
        opacity: 1.0,
    };
    let black = LinearImage::new_zeroed(40, 40);
    let lin_tif = tmp.join("linear_wm.tif");
    save_image_with_watermark(
        &black,
        &lin_tif,
        OutputFormat::Tiff16,
        OutputGamma::Linear,
        0.0,
        Some((&gray_wm, &wm_cfg)),
    )
    .unwrap();
    let DecodedFrame::LinearRgb(dec) = decode_frame(&lin_tif, InputColorSpace::Linear).unwrap()
    else {
        panic!("expected LinearRgb");
    };
    let center_idx = ((20 * dec.width + 20) * 3) as usize;
    let expected = 0.2158 * 65535.0;
    let tol = 0.01 * 65535.0;
    assert!(
        (dec.data[center_idx] as f32 - expected).abs() <= tol,
        "Linear Tiff16 mid-gray watermark should be ~{expected:.0} (±{tol:.0}), got {}",
        dec.data[center_idx]
    );

    // 2. Issue #7 acceptance: 1200x800 proxy vs 6000x4000 full-res watermark pixel parity
    // Build a 400x200 logo with anti-aliased bright circle & transparent background
    let mut logo_rgba = vec![0u8; 400 * 200 * 4];
    for y in 0..200 {
        for x in 0..400 {
            let dx = x as f32 - 200.0;
            let dy = y as f32 - 100.0;
            let dist = (dx * dx + dy * dy).sqrt();
            let alpha = ((80.0 - dist) / 8.0).clamp(0.0, 1.0);
            let idx = (y * 400 + x) * 4;
            logo_rgba[idx] = 240;
            logo_rgba[idx + 1] = 200;
            logo_rgba[idx + 2] = 120;
            logo_rgba[idx + 3] = (alpha * 255.0).round() as u8;
        }
    }
    let logo = LoadedWatermark::from_rgba8(400, 200, logo_rgba);
    let parity_cfg = WatermarkConfig {
        enabled: true,
        image_path: Some(tmp.join("logo.png")),
        scale_pct: 15.0,
        anchor: WatermarkAnchor::BottomRight,
        offset_x_pct: 2.5,
        offset_y_pct: 2.5,
        opacity: 0.85,
    };

    let mut proxy_buf = vec![6000u16; 1200 * 800 * 3];
    let mut full_buf = vec![6000u16; 6000 * 4000 * 3];
    composite_watermark_u16_rgb(&mut proxy_buf, 1200, 800, &logo, &parity_cfg, OutputGamma::Srgb);
    composite_watermark_u16_rgb(&mut full_buf, 6000, 4000, &logo, &parity_cfg, OutputGamma::Srgb);

    // Downsample 6000x4000 -> 1200x800 (exact 5x5 block average) over the watermark ROI and compare
    let mut sq_err = 0.0f64;
    let mut samples = 0usize;
    for py in 650..800 {
        for px in 950..1200 {
            let mut sum = [0.0f64; 3];
            for sy in (py * 5)..(py * 5 + 5) {
                let row = sy * 6000 * 3;
                for sx in (px * 5)..(px * 5 + 5) {
                    let i = row + sx * 3;
                    sum[0] += full_buf[i] as f64;
                    sum[1] += full_buf[i + 1] as f64;
                    sum[2] += full_buf[i + 2] as f64;
                }
            }
            let pi = (py * 1200 + px) * 3;
            for c in 0..3 {
                let diff = (proxy_buf[pi + c] as f64 - sum[c] / 25.0) / 65535.0;
                sq_err += diff * diff;
                samples += 1;
            }
        }
    }
    let rmse = (sq_err / samples as f64).sqrt();
    assert!(
        rmse < 0.005,
        "1200px proxy and 6000px full-res watermark renders should closely match (RMSE={rmse:.5})"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

/// Faz 2: daylight (starless) frames mixed with night frames. Starless windows pass through
/// without being reported as alignment failures; night windows still stack normally.
#[test]
fn test_faz2_starless_frames_pass_through_and_night_frames_stack() {
    use tlstack_core::pipeline::preview_single_window;
    use tlstack_core::{PassthroughConfig, PassthroughMode};

    let tmp = std::env::temp_dir().join("tlstack_test_faz2_passthrough");
    let _ = std::fs::remove_dir_all(&tmp);
    let in_dir = tmp.join("in");
    std::fs::create_dir_all(&in_dir).unwrap();

    let (w, h) = (240u32, 160u32);
    let syn = generate_synthetic_sequence(&SyntheticSceneConfig {
        width: w,
        height: h,
        num_frames: 4,
        num_stars: 90,
        satellite_frame: None,
        ..Default::default()
    });

    // Four daylight frames: a bright gradient with a little deterministic noise and no stars.
    let mut seed = 0x1234_5678_u32;
    let mut day = Vec::new();
    for f in 0..4u32 {
        let mut img = LinearImage::new_zeroed(w, h);
        for y in 0..h {
            for x in 0..w {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = ((seed >> 16) as f32 / 65535.0 - 0.5) * 0.02;
                let base = 0.35 + 0.25 * (y as f32 / h as f32) + 0.01 * f as f32;
                img.set_rgb_f32(x, y, [base + noise, base + noise, base * 1.1 + noise]);
            }
        }
        day.push(img);
    }

    let mut paths = Vec::new();
    for (i, img) in day.iter().chain(syn.frames.iter()).enumerate() {
        let p = in_dir.join(format!("img_{:03}.tif", i + 1));
        save_image(img, &p, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
        paths.push(p);
    }

    let mut cfg = StackConfig::default();
    cfg.window_size = 3;
    cfg.stride = 1;
    cfg.edge_handling = EdgeHandling::KeepFrameCount;
    cfg.input_color = InputColorSpace::Linear;
    cfg.output_gamma = OutputGamma::Linear;
    cfg.stack.mode = StackMode::Mean;
    cfg.stack.ground_mode = GroundMode::AllSky;
    cfg.hot_pixel_sigma = None;

    let load = |p: &std::path::Path| match tlstack_core::io::decode_frame(p, InputColorSpace::Linear)
        .unwrap()
    {
        DecodedFrame::LinearRgb(img) => img,
        _ => panic!("Expected RGB TIFF"),
    };

    // Default: reference-only passthrough.
    let out_ref = tmp.join("out_ref");
    let report = process_sequence(&paths, &out_ref, None, &[], &[], &cfg, None, |_| {}).unwrap();
    assert_eq!(report.output_frames, 8);
    assert_eq!(report.passthrough_frames, 4, "the four daylight windows pass through");
    assert_eq!(
        report.alignment_failures, 1,
        "only the first night window meets a starless neighbour"
    );
    for (i, expected) in day.iter().enumerate() {
        assert!(
            load(&report.output_paths[i]).data == expected.data,
            "daylight frame {i} must pass through untouched"
        );
    }
    // A night window in the middle of the night block is a real stack: less noisy than its
    // reference frame against the clean scene.
    let night_out = load(&report.output_paths[6]);
    assert!(
        night_out.data != syn.frames[2].data,
        "night frames are stacked, not passed through"
    );
    assert!(report.avg_matched_stars > 10.0, "night windows aligned on stars");

    // Preview reports the same decision.
    let prev_day = preview_single_window(&paths, 1, None, &[], &[], &cfg).unwrap();
    assert!(prev_day.passthrough);
    assert_eq!(prev_day.alignment_failures, 0);
    assert!(prev_day.stacked_image.data == day[1].data);
    let prev_night = preview_single_window(&paths, 6, None, &[], &[], &cfg).unwrap();
    assert!(!prev_night.passthrough);

    // Unaligned blend: daylight windows are averaged, which lowers the noise.
    cfg.passthrough.mode = PassthroughMode::UnalignedBlend;
    let out_blend = tmp.join("out_blend");
    let report = process_sequence(&paths, &out_blend, None, &[], &[], &cfg, None, |_| {}).unwrap();
    assert_eq!(report.passthrough_frames, 4);
    let blended = load(&report.output_paths[1]);
    let row_noise = |img: &LinearImage| -> f64 {
        let mut acc = 0.0f64;
        for x in 1..w {
            let d = img.get_rgb_f32(x, 80)[1] as f64 - img.get_rgb_f32(x - 1, 80)[1] as f64;
            acc += d * d;
        }
        (acc / (w - 1) as f64).sqrt()
    };
    assert!(
        row_noise(&blended) < row_noise(&day[1]) * 0.75,
        "blend must reduce noise: {} vs {}",
        row_noise(&blended),
        row_noise(&day[1])
    );

    // Disabled: old behaviour, every starless neighbour is an alignment failure.
    cfg.passthrough = PassthroughConfig {
        enabled: false,
        ..Default::default()
    };
    let out_off = tmp.join("out_off");
    let report = process_sequence(&paths, &out_off, None, &[], &[], &cfg, None, |_| {}).unwrap();
    assert_eq!(report.passthrough_frames, 0);
    assert!(report.alignment_failures >= 6);

    let _ = std::fs::remove_dir_all(&tmp);
}

/// Faz 2 acceptance: a linear sunset ramp with +-15 % frame-to-frame flicker. After the
/// anti-flicker pass the jitter is cut by more than 70 % and the ramp keeps its slope.
#[test]
fn test_faz2_anti_flicker_removes_jitter_and_keeps_sunset_ramp() {
    let tmp = std::env::temp_dir().join("tlstack_test_faz2_flicker");
    let _ = std::fs::remove_dir_all(&tmp);
    let in_dir = tmp.join("in");
    std::fs::create_dir_all(&in_dir).unwrap();

    let (w, h, n) = (96u32, 64u32, 60usize);
    let mut seed = 0xC0FF_EE11_u32;
    let mut uniform = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 8) as f32 / (1u32 << 23) as f32 - 1.0
    };
    let ramp: Vec<f32> = (0..n).map(|i| 1.0 - 0.6 * i as f32 / (n - 1) as f32).collect();
    let flicker: Vec<f32> = (0..n).map(|_| 1.0 + 0.15 * uniform()).collect();

    let mut paths = Vec::new();
    for i in 0..n {
        let level = ramp[i] * flicker[i];
        let mut img = LinearImage::new_zeroed(w, h);
        for y in 0..h {
            for x in 0..w {
                // Sky gradient with a darker foreground band.
                let scene = if y > 48 { 0.08 } else { 0.30 + 0.20 * (y as f32 / 48.0) };
                let v = scene * level;
                img.set_rgb_f32(x, y, [v, v * 0.9, v * 0.8]);
            }
        }
        let p = in_dir.join(format!("img_{:03}.tif", i + 1));
        save_image(&img, &p, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
        paths.push(p);
    }

    let mean_luma = |p: &std::path::Path| -> f64 {
        let img = match tlstack_core::io::decode_frame(p, InputColorSpace::Linear).unwrap() {
            DecodedFrame::LinearRgb(img) => img,
            _ => panic!("Expected RGB TIFF"),
        };
        img.luminance().iter().map(|&v| v as f64).sum::<f64>() / img.pixel_count() as f64
    };
    let rms = |v: &[f64]| (v.iter().map(|x| x * x).sum::<f64>() / v.len() as f64).sqrt();
    // High-frequency flicker: brightness relative to the true ramp, in log units, after
    // removing whatever varies slowly over the whole sequence (a parabola). The slow part is
    // the scene itself (stars drifting through the frame), not flicker.
    let jitter = |lumas: &[f64], ramp: &[f32]| -> f64 {
        let logs: Vec<f64> = lumas.iter().zip(ramp).map(|(l, r)| (l / *r as f64).ln()).collect();
        let n = logs.len() as f64;
        let (mut m, mut b) = ([0.0f64; 5], [0.0f64; 3]);
        for (i, y) in logs.iter().enumerate() {
            let t = 2.0 * i as f64 / (n - 1.0) - 1.0;
            let mut p = 1.0;
            for k in 0..5 {
                m[k] += p;
                if k < 3 {
                    b[k] += p * y;
                }
                p *= t;
            }
        }
        // Symmetric t: odd moments vanish, so the normal equations split.
        let a1 = b[1] / m[2];
        let det = m[0] * m[4] - m[2] * m[2];
        let a0 = (b[0] * m[4] - m[2] * b[2]) / det;
        let a2 = (m[0] * b[2] - m[2] * b[0]) / det;
        let resid: Vec<f64> = logs
            .iter()
            .enumerate()
            .map(|(i, y)| {
                let t = 2.0 * i as f64 / (n - 1.0) - 1.0;
                y - (a0 + a1 * t + a2 * t * t)
            })
            .collect();
        rms(&resid)
    };
    let slope = |lumas: &[f64]| -> f64 {
        let n = lumas.len() as f64;
        let mx = (n - 1.0) / 2.0;
        let my = lumas.iter().sum::<f64>() / n;
        let (mut num, mut den) = (0.0, 0.0);
        for (i, l) in lumas.iter().enumerate() {
            num += (i as f64 - mx) * (l - my);
            den += (i as f64 - mx).powi(2);
        }
        num / den / my
    };

    let mut cfg = StackConfig::default();
    cfg.input_color = InputColorSpace::Linear;
    cfg.output_gamma = OutputGamma::Linear;
    cfg.hot_pixel_sigma = None;
    cfg.edge_handling = EdgeHandling::KeepFrameCount;

    for window in [1usize, 3] {
        cfg.window_size = window;
        cfg.flicker.enabled = false;
        let off = process_sequence(&paths, &tmp.join(format!("off{window}")), None, &[], &[], &cfg, None, |_| {})
            .unwrap();
        cfg.flicker.enabled = true;
        let mut stages = Vec::new();
        let on = process_sequence(&paths, &tmp.join(format!("on{window}")), None, &[], &[], &cfg, None, |p| {
            stages.push(p.stage)
        })
        .unwrap();
        assert_eq!(on.output_frames, n);
        assert!(stages.iter().any(|s| s.starts_with("Measuring brightness")));

        let before: Vec<f64> = off.output_paths.iter().map(|p| mean_luma(p)).collect();
        let after: Vec<f64> = on.output_paths.iter().map(|p| mean_luma(p)).collect();
        let (j0, j1) = (jitter(&before, &ramp), jitter(&after, &ramp));
        assert!(j1 < 0.3 * j0, "window {window}: flicker {j0:.4} -> {j1:.4} (need > 70 % reduction)");

        let true_ramp: Vec<f64> = ramp.iter().map(|&r| r as f64).collect();
        let (s_true, s_after) = (slope(&true_ramp), slope(&after));
        assert!(
            (s_after / s_true - 1.0).abs() < 0.05,
            "window {window}: sunset slope {s_true:.5} -> {s_after:.5}"
        );
    }

    // The same through a real aligned stack: a starry night sequence, window of 3, sky mask.
    let night_n = 48usize;
    let syn = generate_synthetic_sequence(&SyntheticSceneConfig {
        width: 240,
        height: 160,
        num_frames: night_n,
        num_stars: 90,
        rotation_per_frame_rad: 0.004,
        satellite_frame: None,
        num_hot_pixels: 0,
        ..Default::default()
    });
    let night_ramp: Vec<f32> = (0..night_n).map(|i| 1.0 - 0.5 * i as f32 / (night_n - 1) as f32).collect();
    let night_dir = tmp.join("night_in");
    std::fs::create_dir_all(&night_dir).unwrap();
    let mut night_paths = Vec::new();
    for (i, frame) in syn.frames.iter().enumerate() {
        let level = night_ramp[i] * (1.0 + 0.15 * uniform());
        let mut img = frame.clone();
        for v in img.data.iter_mut() {
            *v = float_to_u16(*v as f32 / 65535.0 * level);
        }
        let p = night_dir.join(format!("img_{:03}.tif", i + 1));
        save_image(&img, &p, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
        night_paths.push(p);
    }
    let mut night_cfg = cfg.clone();
    night_cfg.window_size = 3;
    night_cfg.flicker.enabled = false;
    let off = process_sequence(&night_paths, &tmp.join("night_off"), Some(&syn.ground_truth_mask), &[], &[], &night_cfg, None, |_| {})
        .unwrap();
    night_cfg.flicker.enabled = true;
    let on = process_sequence(&night_paths, &tmp.join("night_on"), Some(&syn.ground_truth_mask), &[], &[], &night_cfg, None, |_| {})
        .unwrap();
    assert_eq!(on.passthrough_frames, 0, "night windows are real stacks");
    assert!(on.avg_matched_stars > 10.0);
    assert!(on.alignment_failures <= off.alignment_failures);
    let before: Vec<f64> = off.output_paths.iter().map(|p| mean_luma(p)).collect();
    let after: Vec<f64> = on.output_paths.iter().map(|p| mean_luma(p)).collect();
    let (j0, j1) = (jitter(&before, &night_ramp), jitter(&after, &night_ramp));
    assert!(j1 < 0.3 * j0, "aligned stack: flicker {j0:.4} -> {j1:.4} (need > 70 % reduction)");
    // The overall fade of the stacked sequence is the same with and without anti-flicker.
    assert!(
        (slope(&after) / slope(&before) - 1.0).abs() < 0.05,
        "aligned stack: ramp slope {:.5} -> {:.5}",
        slope(&before),
        slope(&after)
    );

    // All-sky mode ignores a leftover painted mask in the brightness measurement too, exactly
    // as the stack does: with and without the mask the output is byte-identical.
    night_cfg.stack.ground_mode = tlstack_core::stack::GroundMode::AllSky;
    let with_mask = process_sequence(&night_paths, &tmp.join("allsky_mask"), Some(&syn.ground_truth_mask), &[], &[], &night_cfg, None, |_| {})
        .unwrap();
    let without = process_sequence(&night_paths, &tmp.join("allsky_plain"), None, &[], &[], &night_cfg, None, |_| {}).unwrap();
    for (a, b) in with_mask.output_paths.iter().zip(&without.output_paths) {
        assert!(std::fs::read(a).unwrap() == std::fs::read(b).unwrap(), "all-sky output depends on the mask");
    }

    // Strength 0 is the same as off.
    cfg.window_size = 1;
    cfg.flicker.strength = 0.0;
    let zero = process_sequence(&paths, &tmp.join("zero"), None, &[], &[], &cfg, None, |_| {}).unwrap();
    assert_eq!(zero.stage_timings.flicker_measure_secs, 0.0);

    let _ = std::fs::remove_dir_all(&tmp);
}

/// Faz 2: every new stage is off or image-neutral by default, and the astro stage reaches
/// the exported file when it is switched on.
#[test]
fn test_faz2_defaults_are_image_neutral_and_astro_stage_reaches_export() {
    let tmp = std::env::temp_dir().join("tlstack_test_faz2_astro_export");
    let _ = std::fs::remove_dir_all(&tmp);
    let in_dir = tmp.join("in");
    std::fs::create_dir_all(&in_dir).unwrap();

    let syn = generate_synthetic_sequence(&SyntheticSceneConfig {
        width: 320,
        height: 240,
        num_frames: 4,
        num_stars: 120,
        satellite_frame: None,
        ..Default::default()
    });
    let mut paths = Vec::new();
    for (i, img) in syn.frames.iter().enumerate() {
        let p = in_dir.join(format!("img_{:03}.tif", i + 1));
        save_image(img, &p, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
        paths.push(p);
    }
    let load = |p: &std::path::Path| match tlstack_core::io::decode_frame(p, InputColorSpace::Linear)
        .unwrap()
    {
        DecodedFrame::LinearRgb(img) => img,
        _ => panic!("Expected RGB TIFF"),
    };

    let mut cfg = StackConfig::default();
    cfg.input_color = InputColorSpace::Linear;
    cfg.output_gamma = OutputGamma::Linear;
    assert!(!cfg.flicker.is_active() && !cfg.astro.is_active());

    let base = process_sequence(&paths, &tmp.join("base"), Some(&syn.ground_truth_mask), &[], &[], &cfg, None, |_| {})
        .unwrap();
    assert_eq!(base.passthrough_frames, 0);
    assert_eq!(base.stage_timings.astro_secs, 0.0);

    // Passthrough switched off changes nothing for a starry sequence.
    let mut no_pass = cfg.clone();
    no_pass.passthrough.enabled = false;
    let off = process_sequence(&paths, &tmp.join("nopass"), Some(&syn.ground_truth_mask), &[], &[], &no_pass, None, |_| {})
        .unwrap();
    for (a, b) in base.output_paths.iter().zip(&off.output_paths) {
        assert!(std::fs::read(a).unwrap() == std::fs::read(b).unwrap());
    }

    // Astro on: the sky changes, the frozen ground does not.
    let mut astro = cfg.clone();
    astro.astro.star_reduction_enabled = true;
    astro.astro.star_reduction_strength = 1.0;
    astro.astro.star_saturation_enabled = true;
    astro.astro.star_saturation = 2.0;
    let on = process_sequence(&paths, &tmp.join("astro"), Some(&syn.ground_truth_mask), &[], &[], &astro, None, |_| {})
        .unwrap();
    assert!(on.stage_timings.astro_secs > 0.0);
    let (plain, processed) = (load(&base.output_paths[0]), load(&on.output_paths[0]));
    let (mut sky_changed, mut ground_changed) = (0usize, 0usize);
    for y in 0..240u32 {
        for x in 0..320u32 {
            if plain.get_rgb_f32(x, y) != processed.get_rgb_f32(x, y) {
                if syn.ground_truth_mask.get(x, y) > 0.5 {
                    sky_changed += 1;
                } else if y > 230 {
                    ground_changed += 1;
                }
            }
        }
    }
    assert!(sky_changed > 50, "astro stage must reach the exported sky ({sky_changed} px changed)");
    assert_eq!(ground_changed, 0, "deep foreground must be untouched");

    let _ = std::fs::remove_dir_all(&tmp);
}

/// Faz 2 acceptance: EXIF of the real Nikon D5300 NEF frames.
#[test]
#[ignore = "Requires local ~596 MB Nikon NEF dataset in tests/TL01; run with -- --ignored"]
fn test_real_nef_tl01_exif_metadata() {
    use std::path::Path;
    use tlstack_core::io::discover_frames_in_dir;
    use tlstack_core::{read_frame_meta, relative_ev, resolve_optics, OpticsOverride, OpticsSource};

    let tl01_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("tests")
        .join("TL01");
    assert!(
        tl01_dir.is_dir(),
        "Expected real-RAW dataset directory at {}",
        tl01_dir.display()
    );
    let frames = discover_frames_in_dir(&tl01_dir).unwrap();
    assert!(!frames.is_empty());

    let metas: Vec<_> = frames.iter().take(5).map(|p| read_frame_meta(p).unwrap()).collect();
    let m = &metas[0];
    println!("TL01 metadata: {m:?}");
    assert!(m.make.as_deref().unwrap().to_ascii_uppercase().contains("NIKON"));
    assert!(m.model.as_deref().unwrap().contains("D5300"));
    let focal = m.focal_length_mm.expect("FocalLength");
    assert!((4.0..=600.0).contains(&focal), "focal length {focal}");
    let iso = m.iso.expect("ISO");
    assert!((100..=25600).contains(&iso), "ISO {iso}");
    let exposure = m.exposure_time_s.expect("ExposureTime");
    assert!(exposure > 0.0 && exposure <= 60.0, "exposure {exposure}");

    let optics = resolve_optics(m, &OpticsOverride::default(), 6000, 4000).unwrap();
    assert_eq!(optics.pitch_source, OpticsSource::SensorTable);
    assert!((optics.pixel_pitch_um - 3.92).abs() < 0.02);
    assert!(relative_ev(&metas).iter().all(|ev| ev.is_some()));
}

/// Write `img` (values taken as-is, 8 bit) as a JPEG carrying ISO / shutter / aperture EXIF.
fn write_jpeg_with_exif(path: &std::path::Path, img: &LinearImage, iso: u16, exposure_s: u32) {
    use kexif::experimental::Writer;
    use kexif::{Field, In, Rational, Tag, Value};
    let rgb8: Vec<u8> = img.data.iter().map(|v| (v >> 8) as u8).collect();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95)
        .encode(&rgb8, img.width, img.height, image::ExtendedColorType::Rgb8)
        .unwrap();
    let fields = [
        Field { tag: Tag::Make, ifd_num: In::PRIMARY, value: Value::Ascii(vec![b"TEST".to_vec()]) },
        Field {
            tag: Tag::ExposureTime,
            ifd_num: In::PRIMARY,
            value: Value::Rational(vec![Rational { num: exposure_s, denom: 1 }]),
        },
        Field { tag: Tag::FNumber, ifd_num: In::PRIMARY, value: Value::Rational(vec![Rational { num: 28, denom: 10 }]) },
        Field { tag: Tag::PhotographicSensitivity, ifd_num: In::PRIMARY, value: Value::Short(vec![iso]) },
    ];
    let mut writer = Writer::new();
    for f in &fields {
        writer.push_field(f);
    }
    let mut tiff = std::io::Cursor::new(Vec::new());
    writer.write(&mut tiff, false).unwrap();
    let tiff = tiff.into_inner();
    // SOI, then an APP1 "Exif" segment, then the rest of the encoded file.
    let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
    out.extend_from_slice(&((tiff.len() + 8) as u16).to_be_bytes());
    out.extend_from_slice(b"Exif\0\0");
    out.extend_from_slice(&tiff);
    out.extend_from_slice(&jpeg[2..]);
    std::fs::write(path, out).unwrap();
}

/// Mean pixel value (0..1) of a linear 16-bit TIFF written by the pipeline.
fn tiff_mean(path: &std::path::Path) -> f64 {
    match tlstack_core::io::decode_frame(path, InputColorSpace::Linear).unwrap() {
        DecodedFrame::LinearRgb(img) => img.data.iter().map(|v| *v as f64).sum::<f64>() / img.data.len() as f64 / 65535.0,
        DecodedFrame::Bayer(_) => panic!("expected RGB output"),
    }
}

/// Faz 3 acceptance: a synthetic Holy Grail sequence whose EXIF shows a 1 EV ISO step. The
/// scene fades smoothly; the camera doubles ISO half way. With step compensation the jump
/// between frames is gone, the first and last frame keep their brightness, anti-flicker on
/// top does not re-introduce a step, and no source file is modified.
#[test]
fn test_faz3_holy_grail_exif_iso_step_is_removed() {
    use tlstack_core::pipeline::preview_single_window;
    let tmp = std::env::temp_dir().join("tlstack_test_faz3_holy_grail");
    let _ = std::fs::remove_dir_all(&tmp);
    let in_dir = tmp.join("in");
    std::fs::create_dir_all(&in_dir).unwrap();

    let (n, step_at) = (40usize, 20usize);
    let mut paths = Vec::new();
    for i in 0..n {
        // Scene loses one stop every 20 frames; ISO 800 -> 1600 at frame 20.
        let scene = 2f32.powf(-(i as f32) / 20.0);
        let iso_gain = if i >= step_at { 2.0 } else { 1.0 };
        let level = 0.30 * scene * iso_gain;
        let mut img = LinearImage::new_zeroed(96, 64);
        for y in 0..64u32 {
            for x in 0..96u32 {
                let v = level * (0.8 + 0.4 * x as f32 / 96.0);
                img.set_rgb_f32(x, y, [v, v * 0.9, v * 0.8]);
            }
        }
        let p = in_dir.join(format!("hg_{:03}.jpg", i + 1));
        write_jpeg_with_exif(&p, &img, if i >= step_at { 1600 } else { 800 }, 10);
        paths.push(p);
    }
    let source_bytes: Vec<Vec<u8>> = paths.iter().map(|p| std::fs::read(p).unwrap()).collect();
    let source_mtime: Vec<_> = paths.iter().map(|p| std::fs::metadata(p).unwrap().modified().unwrap()).collect();

    // The metadata really carries the step.
    let metas = tlstack_core::read_sequence_meta(&paths);
    assert_eq!(metas[0].iso, Some(800));
    assert_eq!(metas[step_at].iso, Some(1600));
    assert_eq!(tlstack_core::count_exif_steps(&tlstack_core::relative_ev(&metas)), 1);

    let mut cfg = StackConfig::default();
    cfg.input_color = InputColorSpace::Linear;
    cfg.output_gamma = OutputGamma::Linear;
    cfg.hot_pixel_sigma = None;
    cfg.edge_handling = EdgeHandling::KeepFrameCount;
    let max_jump = |lumas: &[f64]| lumas.windows(2).map(|w| (w[1] / w[0]).log2().abs()).fold(0.0f64, f64::max);
    let run = |cfg: &StackConfig, name: &str| {
        let report = process_sequence(&paths, &tmp.join(name), None, &[], &[], cfg, None, |_| {}).unwrap();
        let lumas: Vec<f64> = report.output_paths.iter().map(|p| tiff_mean(p)).collect();
        (report, lumas)
    };

    for window in [1usize, 3] {
        cfg.window_size = window;
        cfg.flicker.enabled = false;
        cfg.keyframes.exif_compensation = false;
        let (plain_report, plain) = run(&cfg, &format!("plain{window}"));
        assert_eq!(plain_report.exif_compensated_frames, 0);
        assert!(max_jump(&plain) > 0.5, "window {window}: the uncorrected sequence has the step");

        cfg.keyframes.exif_compensation = true;
        let (report, fixed) = run(&cfg, &format!("fixed{window}"));
        assert_eq!(report.exif_compensated_frames, step_at - 1);
        assert!(
            max_jump(&fixed) < 0.1,
            "window {window}: largest frame-to-frame jump {:.3} EV (was {:.3})",
            max_jump(&fixed),
            max_jump(&plain)
        );
        // First and last frame keep their brightness: the sequence still ends as dark as shot.
        assert!((fixed[0] / plain[0] - 1.0).abs() < 0.03);
        assert!((fixed[n - 1] / plain[n - 1] - 1.0).abs() < 0.03);

        // Anti-flicker on top: it sees the already compensated frames, so nothing is
        // corrected twice and no opposite step appears.
        cfg.flicker.enabled = true;
        let (_, both) = run(&cfg, &format!("both{window}"));
        assert!(max_jump(&both) < 0.1, "window {window} with anti-flicker: {:.3} EV", max_jump(&both));
        assert!((both[0] / plain[0] - 1.0).abs() < 0.1 && (both[n - 1] / plain[n - 1] - 1.0).abs() < 0.1);
    }

    // The single-window preview shows the same brightness as the exported frame.
    cfg.window_size = 3;
    cfg.flicker.enabled = false;
    let (_, fixed) = run(&cfg, "for_preview");
    let preview = preview_single_window(&paths, 12, None, &[], &[], &cfg).unwrap();
    let preview_mean = preview.stacked_image.data.iter().map(|v| *v as f64).sum::<f64>()
        / preview.stacked_image.data.len() as f64
        / 65535.0;
    assert!((preview_mean / fixed[12] - 1.0).abs() < 0.02, "preview {preview_mean} vs export {}", fixed[12]);

    // Nothing was written to the source frames.
    for (i, p) in paths.iter().enumerate() {
        assert!(std::fs::read(p).unwrap() == source_bytes[i], "source frame {i} was modified");
        assert_eq!(std::fs::metadata(p).unwrap().modified().unwrap(), source_mtime[i]);
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

/// Faz 3: the develop stage and its keyframes reach the exported frames; with the master
/// switch off (the default) the output is byte-identical to a build without the stage.
#[test]
fn test_faz3_develop_and_keyframes_reach_export() {
    use tlstack_core::{CurvePoints, Keyframe};
    let tmp = std::env::temp_dir().join("tlstack_test_faz3_develop_export");
    let _ = std::fs::remove_dir_all(&tmp);
    let in_dir = tmp.join("in");
    std::fs::create_dir_all(&in_dir).unwrap();
    let n = 9usize;
    let mut paths = Vec::new();
    for i in 0..n {
        let mut img = LinearImage::new_zeroed(64, 48);
        for y in 0..48u32 {
            for x in 0..64u32 {
                let v = 0.05 + 0.25 * x as f32 / 64.0;
                img.set_rgb_f32(x, y, [v, v * 0.8, v * 0.6]);
            }
        }
        let p = in_dir.join(format!("dev_{:03}.tif", i + 1));
        save_image(&img, &p, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
        paths.push(p);
    }
    let mut cfg = StackConfig::default();
    cfg.input_color = InputColorSpace::Linear;
    cfg.output_gamma = OutputGamma::Linear;
    cfg.hot_pixel_sigma = None;
    cfg.window_size = 1;
    let run = |cfg: &StackConfig, name: &str| {
        let report = process_sequence(&paths, &tmp.join(name), None, &[], &[], cfg, None, |_| {}).unwrap();
        let lumas: Vec<f64> = report.output_paths.iter().map(|p| tiff_mean(p)).collect();
        (report, lumas)
    };

    let (base_report, base) = run(&cfg, "base");
    assert_eq!(base_report.stage_timings.develop_secs, 0.0);
    // Values set but master switch off: byte-identical output.
    cfg.develop.exposure = 1.0;
    cfg.develop.saturation = -50.0;
    let (off_report, _) = run(&cfg, "off");
    for (a, b) in base_report.output_paths.iter().zip(&off_report.output_paths) {
        assert!(std::fs::read(a).unwrap() == std::fs::read(b).unwrap());
    }

    // Master switch on: one stop brighter.
    cfg.develop.enabled = true;
    cfg.develop.saturation = 0.0;
    let (on_report, on) = run(&cfg, "on");
    assert!(on_report.stage_timings.develop_secs > 0.0);
    for (a, b) in base.iter().zip(&on) {
        assert!((b / a - 2.0).abs() < 0.02, "{a} -> {b}");
    }

    // Keyframes: exposure 0 on the first frame, +1 on the last, a curve change in between.
    cfg.develop.exposure = 0.0;
    cfg.keyframes.keyframes = vec![
        Keyframe { frame: "dev_001.tif".into(), ..Default::default() },
        Keyframe {
            frame: "DEV_009.TIF".into(),
            exposure: 1.0,
            curve: Some(CurvePoints(vec![[0.0, 0.0], [0.5, 0.6], [1.0, 1.0]])),
            ..Default::default()
        },
        Keyframe { frame: "not_in_this_folder.tif".into(), exposure: 4.0, ..Default::default() },
    ];
    let (key_report, keyed) = run(&cfg, "keyed");
    assert_eq!(key_report.unmatched_keyframes, vec!["not_in_this_folder.tif".to_string()]);
    assert!((keyed[0] / base[0] - 1.0).abs() < 0.01, "first keyframe is neutral");
    assert!(keyed[n - 1] / base[n - 1] > 2.0, "last keyframe: +1 EV and a lifted curve");
    for i in 1..n {
        assert!(keyed[i] > keyed[i - 1], "brightness rises smoothly between the keyframes");
    }
    let steps: Vec<f64> = keyed.windows(2).map(|w| (w[1] / w[0]).log2()).collect();
    assert!(steps.iter().all(|s| *s < 0.35), "no sudden step: {steps:?}");

    let _ = std::fs::remove_dir_all(&tmp);
}

fn tiff_rgb(path: &std::path::Path) -> LinearImage {
    match tlstack_core::io::decode_frame(path, InputColorSpace::Linear).unwrap() {
        DecodedFrame::LinearRgb(img) => img,
        DecodedFrame::Bayer(_) => panic!("expected RGB output"),
    }
}

/// Faz 4 acceptance: the same mask layers exported at proxy size and at three times that
/// size cover the same part of the picture with the same softness, because every position
/// and feather is proportional to the frame. Also: layers reach the export on their own
/// (global adjustments off), the master switch gives byte-identical output, layers are
/// applied before orientation, and no source file is touched.
#[test]
fn test_faz4_mask_layers_match_between_proxy_and_export_size() {
    use tlstack_core::{BrushMask, MaskShape, MaskStack, RadialMask};
    let tmp = std::env::temp_dir().join("tlstack_test_faz4_masks");
    let _ = std::fs::remove_dir_all(&tmp);

    let mut brush = BrushMask::for_frame(3, 2);
    brush.stroke((0.12, 0.3), (0.5, 0.75), 0.07, 1.0, false);
    let mut masks = MaskStack::default();
    masks.add(MaskShape::Radial(RadialMask { cx: 0.72, cy: 0.3, rx: 0.3, ry: 0.16, angle_deg: 25.0 }));
    masks.add(MaskShape::Brush(brush));
    masks.add(MaskShape::Sky);
    masks.add(MaskShape::Foreground);
    masks.layers[0].feather = 60.0;
    masks.layers[0].adjust.exposure = 1.0;
    masks.layers[1].feather = 30.0;
    masks.layers[1].adjust.exposure = -1.0;
    masks.layers[2].feather = 40.0;
    masks.layers[2].adjust.temperature = -60.0;
    masks.layers[3].feather = 40.0;
    masks.layers[3].adjust.saturation = -100.0;
    masks.layers[3].adjust.exposure = 0.5;

    // Flat warm grey frames, so everything seen in the output is the layers' doing.
    let export_at = |scale: u32, masks: &MaskStack, name: &str, turn: bool| {
        let (w, h) = (480 * scale, 320 * scale);
        let dir = tmp.join(format!("in_{scale}"));
        std::fs::create_dir_all(&dir).unwrap();
        let mut paths = Vec::new();
        for i in 0..2 {
            let mut img = LinearImage::new_zeroed(w, h);
            for px in img.data.chunks_mut(3) {
                px.copy_from_slice(&[14000, 12000, 9000]);
            }
            let p = dir.join(format!("m_{i}.tif"));
            if !p.exists() {
                save_image(&img, &p, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
            }
            paths.push(p);
        }
        // Sky above a slanted horizon, painted at a fixed size independent of the frame.
        let (mw, mh) = (600u32, 400u32);
        let mut sky = SkyMask::empty(mw, mh);
        for y in 0..mh {
            for x in 0..mw {
                if (y as f32) < 180.0 + 0.15 * x as f32 {
                    sky.alpha[(y * mw + x) as usize] = 1.0;
                }
            }
        }
        let mut cfg = StackConfig::default();
        cfg.input_color = InputColorSpace::Linear;
        cfg.output_gamma = OutputGamma::Linear;
        cfg.hot_pixel_sigma = None;
        cfg.window_size = 1;
        cfg.masks = masks.clone();
        if turn {
            cfg.orientation.rotate_cw();
        }
        let before: Vec<Vec<u8>> = paths.iter().map(|p| std::fs::read(p).unwrap()).collect();
        let report = process_sequence(&paths, &tmp.join(name), Some(&sky), &[], &[], &cfg, None, |_| {}).unwrap();
        let after: Vec<Vec<u8>> = paths.iter().map(|p| std::fs::read(p).unwrap()).collect();
        assert!(before == after, "source frames must not change");
        (tiff_rgb(&report.output_paths[0]), report)
    };

    let (small, small_report) = export_at(1, &masks, "small", false);
    let (large, _) = export_at(3, &masks, "large", false);
    assert!(small_report.stage_timings.masks_secs > 0.0);
    assert_eq!(small_report.stage_timings.develop_secs, 0.0, "layers do not need the global stage");
    assert_eq!((large.width, large.height), (small.width * 3, small.height * 3));

    // Average the large export down 3x3 and compare pixel by pixel.
    let (mut worst, mut soft, mut changed) = (0i32, 0usize, 0usize);
    for y in 0..small.height {
        for x in 0..small.width {
            for c in 0..3usize {
                let mut sum = 0u32;
                for dy in 0..3 {
                    for dx in 0..3 {
                        sum += large.data[(((y * 3 + dy) * large.width + x * 3 + dx) * 3) as usize + c] as u32;
                    }
                }
                let a = small.data[((y * small.width + x) * 3) as usize + c] as i32;
                worst = worst.max((a - (sum / 9) as i32).abs());
            }
            let r = small.data[((y * small.width + x) * 3) as usize];
            if r != 14000 {
                changed += 1;
            }
            // Pixels inside the radial layer's fade: strictly between untouched and +1 EV.
            if x > small.width / 2 && y < small.height / 2 && r > 15500 && r < 26000 {
                soft += 1;
            }
        }
    }
    assert!(changed > (small.width * small.height / 2) as usize, "the layers must act ({changed} px)");
    assert!(soft > 2000, "the comparison must include soft edges ({soft} px)");
    // 2 % of full scale: the layers sit in the same place and fade over the same share of the frame.
    assert!(worst < 1300, "proxy-size and export-size outputs differ by {worst} of 65535");

    // Master switch off: exactly the output without any layer.
    let (plain, plain_report) = export_at(1, &MaskStack::default(), "plain", false);
    let mut off = masks.clone();
    off.enabled = false;
    let (_, off_report) = export_at(1, &off, "off", false);
    assert!(
        std::fs::read(&plain_report.output_paths[0]).unwrap() == std::fs::read(&off_report.output_paths[0]).unwrap()
    );
    assert!(plain.data.chunks(3).all(|p| p == [14000, 12000, 9000]));

    // Layers are placed on the sensor frame and turned with the picture.
    let (turned, _) = export_at(1, &masks, "turned", true);
    let mut o = tlstack_core::transform::Orientation::IDENTITY;
    o.rotate_cw();
    assert!(turned.data == o.apply_to_image(&small).data);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_gpu_pipeline_parity_and_forced_cpu_fallback() {
    use tlstack_core::{
        gpu_device_info, lock_gpu_test, with_forced_gpu_failure_for_test, ComputeMode, LocalAdjust,
        MaskLayer, MaskShape, RadialMask,
    };

    let tmp = std::env::temp_dir().join(format!(
        "tlstack_gpu_e2e_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let in_dir = tmp.join("in");
    std::fs::create_dir_all(&in_dir).unwrap();

    let scene_cfg = SyntheticSceneConfig {
        width: 240,
        height: 160,
        num_frames: 4,
        rotation_per_frame_rad: 0.012,
        radial_distortion_k1: -0.14,
        noise_sigma: 0.025,
        num_stars: 90,
        satellite_frame: Some(1),
        num_hot_pixels: 20,
    };
    let seq = generate_synthetic_sequence(&scene_cfg);
    let mut paths = Vec::new();
    for (i, f) in seq.frames.iter().enumerate() {
        let p = in_dir.join(format!("frame_{i:03}.tif"));
        save_image(f, &p, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
        paths.push(p);
    }

    let mut cfg = StackConfig::default();
    cfg.window_size = 3;
    cfg.stride = 1;
    cfg.input_color = InputColorSpace::Linear;
    cfg.output_gamma = OutputGamma::Linear;
    cfg.output_format = OutputFormat::Tiff16;
    cfg.develop.enabled = true;
    cfg.develop.exposure = 0.25;
    cfg.develop.contrast = 15.0;
    cfg.develop.clarity = 20.0;
    cfg.develop.vibrance = 15.0;
    cfg.masks.enabled = true;
    cfg.masks.layers.push(MaskLayer {
        name: "Glow".into(),
        enabled: true,
        invert: false,
        opacity: 0.8,
        feather: 35.0,
        shape: MaskShape::Radial(RadialMask {
            cx: 0.5,
            cy: 0.35,
            rx: 0.3,
            ry: 0.2,
            angle_deg: 0.0,
        }),
        adjust: LocalAdjust {
            exposure: 0.2,
            contrast: 10.0,
            temperature: 8.0,
            tint: 0.0,
            saturation: 12.0,
        },
    });

    // 1. CPU reference run
    cfg.compute.compute_mode = ComputeMode::Cpu;
    let rep_cpu = process_sequence(
        &paths,
        &tmp.join("out_cpu"),
        Some(&seq.ground_truth_mask),
        &[],
        &[],
        &cfg,
        None,
        |_| {},
    )
    .unwrap();
    assert_eq!(rep_cpu.compute_backend_used, "CPU");
    assert!(rep_cpu.gpu_fallback_warning.is_none());
    let cpu_out: Vec<LinearImage> = rep_cpu.output_paths.iter().map(|p| tiff_rgb(p)).collect();

    // 2. Forced GPU failure -> must fall back cleanly to CPU and produce bit-identical output + warning
    cfg.compute.compute_mode = ComputeMode::Gpu;
    let rep_fb = with_forced_gpu_failure_for_test(|| {
        process_sequence(
            &paths,
            &tmp.join("out_fb"),
            Some(&seq.ground_truth_mask),
            &[],
            &[],
            &cfg,
            None,
            |_| {},
        )
        .unwrap()
    });
    assert_eq!(rep_fb.compute_backend_used, "CPU (fallback)");
    assert!(
        rep_fb
            .gpu_fallback_warning
            .as_deref()
            .is_some_and(|w| w.contains("GPU unavailable — running on CPU")),
        "expected fallback warning, got {:?}",
        rep_fb.gpu_fallback_warning
    );
    let fb_out: Vec<LinearImage> = rep_fb.output_paths.iter().map(|p| tiff_rgb(p)).collect();
    assert_eq!(cpu_out.len(), fb_out.len());
    for (a, b) in cpu_out.iter().zip(&fb_out) {
        assert_eq!(a.data, b.data, "CPU fallback must match CPU output bit-for-bit");
    }

    // 3. Real GPU run (when host has a GPU adapter) -> verify parity vs CPU
    let _gpu_guard = lock_gpu_test();
    if gpu_device_info().available {
        let rep_gpu = process_sequence(
            &paths,
            &tmp.join("out_gpu"),
            Some(&seq.ground_truth_mask),
            &[],
            &[],
            &cfg,
            None,
            |_| {},
        )
        .unwrap();
        assert!(
            rep_gpu.compute_backend_used.starts_with("GPU"),
            "expected GPU backend, got {}",
            rep_gpu.compute_backend_used
        );
        assert!(rep_gpu.gpu_fallback_warning.is_none());
        let gpu_out: Vec<LinearImage> = rep_gpu.output_paths.iter().map(|p| tiff_rgb(p)).collect();
        assert_eq!(cpu_out.len(), gpu_out.len());
        for (a, b) in cpu_out.iter().zip(&gpu_out) {
            let mut within_4 = 0usize;
            let mut sq = 0.0f64;
            for (&x, &y) in a.data.iter().zip(&b.data) {
                if x.abs_diff(y) <= 4 {
                    within_4 += 1;
                }
                let d = (x as f64 - y as f64) / 65535.0;
                sq += d * d;
            }
            let frac = within_4 as f64 / a.data.len() as f64;
            let rmse = (sq / a.data.len() as f64).sqrt();
            assert!(
                frac >= 0.995 && rmse < 2e-4,
                "E2E GPU vs CPU parity failed: within_4={:.3}%, rmse={rmse:.6}",
                frac * 100.0
            );
        }
    }

    let _ = std::fs::remove_dir_all(&tmp);
}

/// With plate solving off (the default) the pipeline output must stay bit-identical.
/// The first baseline was v0.5.3. It was rewritten for the sky background next to the ground
/// in `detect_stars`: that moves the alignment by a fraction of a pixel when there is a sky mask.
/// A second time for stacks that take the mean brightness of their window (2026-12-29).
/// Set `TLSTACK_WRITE_BASELINE=1` to rewrite it, only for a change of the output that is meant.
#[test]
fn plate_solve_off_is_bit_identical() {
    let seq = generate_synthetic_sequence(&SyntheticSceneConfig::default());
    let dir = std::env::temp_dir().join(format!("tlstack_plate_solve_off_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let in_dir = dir.join("in");
    let out_dir = dir.join("out");
    std::fs::create_dir_all(&in_dir).unwrap();
    let mut paths = Vec::new();
    for (i, frame) in seq.frames.iter().enumerate() {
        let p = in_dir.join(format!("frame_{i:03}.tif"));
        save_image(frame, &p, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
        paths.push(p);
    }
    let cfg = StackConfig {
        input_color: tlstack_core::io::InputColorSpace::Linear,
        compute: tlstack_core::compute::ComputeSettings {
            compute_mode: tlstack_core::compute::ComputeMode::Cpu,
            ..Default::default()
        },
        ..StackConfig::default()
    };
    let report = process_sequence(
        &paths,
        &out_dir,
        Some(&seq.ground_truth_mask),
        &[],
        &[],
        &cfg,
        None,
        |_| {},
    )
    .unwrap();
    let hashes: Vec<String> = report
        .output_paths
        .iter()
        .map(|p| tlstack_core::catalog::sha256_file(p).unwrap())
        .collect();
    #[cfg(windows)]
    {
        let _ = std::fs::remove_dir_all(&dir);
        let baseline = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data/plate_solve_off_baseline.json");
        if std::env::var("TLSTACK_WRITE_BASELINE").as_deref() == Ok("1") {
            std::fs::write(&baseline, serde_json::to_string_pretty(&hashes).unwrap() + "\n")
                .unwrap();
            return;
        }
        let expected: Vec<String> =
            serde_json::from_str(&std::fs::read_to_string(&baseline).unwrap()).unwrap();
        assert_eq!(hashes, expected, "plate_solve off changed the pipeline output");
    }
    // The stored baseline is generated on Windows; libm rounding differs on Linux/macOS.
    #[cfg(not(windows))]
    {
        let report_again = process_sequence(
            &paths,
            &dir.join("out2"),
            Some(&seq.ground_truth_mask),
            &[],
            &[],
            &cfg,
            None,
            |_| {},
        )
        .unwrap();
        let hashes_again: Vec<String> = report_again
            .output_paths
            .iter()
            .map(|p| tlstack_core::catalog::sha256_file(p).unwrap())
            .collect();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(hashes, hashes_again, "plate_solve off output is not deterministic");
    }
}

fn plate_solve_sequence(
    tag: &str,
    empty_frames: &[usize],
    time_override: Option<(usize, i64)>,
) -> (
    std::path::PathBuf,
    Vec<std::path::PathBuf>,
    Vec<nalgebra::Matrix3<f64>>,
) {
    use kexif::experimental::Writer;
    use kexif::{Field, In, Tag, Value};
    use tlstack_core::exif::read_frame_meta;
    use tlstack_core::pipeline::SIDEREAL_RATE_RAD_S;
    use tlstack_core::platesolve::synthetic::{project_field, synthetic_catalog, FieldOptions};
    use tlstack_core::platesolve::{rotation_looking_at, SolveCamera};

    struct Rng(u64);
    impl Rng {
        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }
        fn next_f64(&mut self) -> f64 {
            ((self.next_u64() >> 11) as f64) * (1.0 / ((1_u64 << 53) as f64))
        }
        fn next_normal(&mut self) -> f32 {
            let u1 = self.next_f64().max(1e-300);
            let u2 = self.next_f64();
            ((-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()) as f32
        }
    }

    let dir = std::env::temp_dir().join(format!("tlstack_ps_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let in_dir = dir.join("in");
    std::fs::create_dir_all(&in_dir).unwrap();

    let camera = SolveCamera {
        width: 1200,
        height: 800,
        focal_px: 1000.0,
        k1: -0.02,
        pp_shift: (0.0, 0.0),
    };
    let base_rot = rotation_looking_at(280.0, 40.0, 10.0);
    let catalog = synthetic_catalog();
    let mut paths = Vec::with_capacity(10);
    let mut truths = Vec::with_capacity(10);

    for k in 0..10usize {
        let a = SIDEREAL_RATE_RAD_S * (30.0 * k as f64);
        let (sa, ca) = a.sin_cos();
        let rz = nalgebra::Matrix3::new(ca, -sa, 0.0, sa, ca, 0.0, 0.0, 0.0, 1.0);
        let truth_k = rz * base_rot;
        truths.push(truth_k);

        let (w, h) = (camera.width as usize, camera.height as usize);
        let mut rng = Rng(0x5053_0000 + k as u64);
        let mut buf = vec![0.0_f32; w * h];
        for px in &mut buf {
            *px = 1000.0 + 20.0 * rng.next_normal();
        }
        if !empty_frames.contains(&k) {
            let stars = project_field(
                catalog,
                &camera,
                &truth_k,
                &FieldOptions {
                    centroid_sigma_px: 0.0,
                    drop_fraction: 0.0,
                    extra_fraction: 0.0,
                    max_stars: 600,
                    mirror_x: false,
                    seed: k as u64,
                },
            );
            let max_flux = stars.iter().map(|s| s.flux).fold(0.0_f32, f32::max).max(1.0);
            let inv_2s2 = 1.0_f32 / (2.0 * 1.3 * 1.3);
            for s in &stars {
                let amp = 50_000.0 * (s.flux / max_flux);
                let cx = s.x;
                let cy = s.y;
                let x0 = (cx.floor() as i32 - 6).max(0) as usize;
                let x1 = (cx.ceil() as i32 + 6).min(w as i32 - 1) as usize;
                let y0 = (cy.floor() as i32 - 6).max(0) as usize;
                let y1 = (cy.ceil() as i32 + 6).min(h as i32 - 1) as usize;
                for y in y0..=y1 {
                    let dy = y as f32 - cy;
                    let row = y * w;
                    for x in x0..=x1 {
                        let dx = x as f32 - cx;
                        buf[row + x] += amp * (-(dx * dx + dy * dy) * inv_2s2).exp();
                    }
                }
            }
        }
        let mut img = LinearImage::new_zeroed(camera.width, camera.height);
        for (i, &v) in buf.iter().enumerate() {
            let u = v.clamp(0.0, 65535.0).round() as u16;
            img.data[i * 3] = u;
            img.data[i * 3 + 1] = u;
            img.data[i * 3 + 2] = u;
        }
        let p = in_dir.join(format!("frame_{k:03}.png"));
        save_image(&img, &p, OutputFormat::Png16, OutputGamma::Linear, 0.0).unwrap();

        let extra = match time_override {
            Some((idx, off)) if idx == k => off,
            _ => 0,
        };
        let total = 21_i64 * 3600 + 30 * k as i64 + extra;
        let day = 19 + total.div_euclid(86_400);
        let rem = total.rem_euclid(86_400);
        let dt = format!(
            "2026:12:{day:02} {:02}:{:02}:{:02}",
            rem / 3600,
            (rem % 3600) / 60,
            rem % 60
        );
        let mut writer = Writer::new();
        let field = Field {
            tag: Tag::DateTimeOriginal,
            ifd_num: In::PRIMARY,
            value: Value::Ascii(vec![dt.as_bytes().to_vec()]),
        };
        writer.push_field(&field);
        let mut exif_buf = std::io::Cursor::new(Vec::new());
        writer.write(&mut exif_buf, false).unwrap();
        let exif_data = exif_buf.into_inner();
        let mut crc = flate2::Crc::new();
        crc.update(b"eXIf");
        crc.update(&exif_data);
        let mut png = std::fs::read(&p).unwrap();
        let mut chunk = Vec::with_capacity(12 + exif_data.len());
        chunk.extend_from_slice(&(exif_data.len() as u32).to_be_bytes());
        chunk.extend_from_slice(b"eXIf");
        chunk.extend_from_slice(&exif_data);
        chunk.extend_from_slice(&crc.sum().to_be_bytes());
        png.splice(33..33, chunk);
        std::fs::write(&p, png).unwrap();
        paths.push(p);
    }
    assert_eq!(
        read_frame_meta(&paths[0]).unwrap().datetime_original.as_deref(),
        Some("2026:12:19 21:00:00")
    );
    (dir, paths, truths)
}

fn plate_solve_test_config() -> StackConfig {
    use std::sync::Arc;
    use std::time::Duration;
    use tlstack_core::catalog::StarCatalog;
    use tlstack_core::compute::{ComputeMode, ComputeSettings};
    use tlstack_core::exif::OpticsOverride;
    use tlstack_core::pipeline::PlateSolveConfig;
    use tlstack_core::platesolve::synthetic::synthetic_catalog;

    StackConfig {
        window_size: 3,
        stride: 1,
        edge_handling: EdgeHandling::FullWindowsOnly,
        input_color: InputColorSpace::Linear,
        compute: ComputeSettings {
            compute_mode: ComputeMode::Cpu,
            ..Default::default()
        },
        plate_solve: Some(PlateSolveConfig {
            catalog: Arc::new(StarCatalog::open(&synthetic_catalog().directory, false).unwrap()),
            optics: OpticsOverride {
                focal_length_mm: Some(5.0),
                pixel_pitch_um: Some(5.0),
            },
            budget: Duration::from_secs(10),
            every_window: true,
        }),
        ..Default::default()
    }
}

#[test]
fn every_window_gets_a_solution() {
    use tlstack_core::platesolve::rotation_angle_deg;

    let (dir, paths, truths) = plate_solve_sequence("all_ok", &[], None);
    let out = dir.join("out");
    let cfg = plate_solve_test_config();
    let report = process_sequence(&paths, &out, None, &[], &[], &cfg, None, |_| {}).unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(report.plate_solutions.len(), 8);
    assert!(report.stage_timings.plate_solve_secs > 0.0);
    for (i, ws) in report.plate_solutions.iter().enumerate() {
        assert_eq!(ws.output_index, i);
        let sol = ws.result.as_ref().expect("window should solve");
        assert_eq!(sol.hinted, i > 0, "window {i} hinted={}", sol.hinted);
        let err = rotation_angle_deg(&truths[i + 1], &sol.rotation_matrix());
        assert!(err < 0.1, "window {i} rotation err={err:.4} deg");
        assert!(sol.fit_px < 1.0, "window {i} fit_px={:.4}", sol.fit_px);
    }
}

#[test]
fn hint_failure_falls_back_to_blind() {
    let (dir, paths, _) = plate_solve_sequence("gap", &[], Some((5, 7200)));
    let out = dir.join("out");
    let cfg = plate_solve_test_config();
    let report = process_sequence(&paths, &out, None, &[], &[], &cfg, None, |_| {}).unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(report.plate_solutions.len(), 8);
    // Frame 5 is the centre of window output_index 4 (window frames 4, 5, 6).
    let sol = report.plate_solutions[4].result.as_ref().expect("window 4 should solve blind");
    assert!(!sol.hinted, "window centred on frame 5 must fall back to blind");
}

#[test]
fn cloudy_window_does_not_stop_the_run() {
    let (dir, paths, _) = plate_solve_sequence("cloudy", &[3, 4, 5], None);
    let out = dir.join("out");
    let cfg = plate_solve_test_config();
    let report = process_sequence(&paths, &out, None, &[], &[], &cfg, None, |_| {}).unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(report.output_frames, 8);
    assert_eq!(report.plate_solutions.len(), 8);
    // Window centred on frame 4 is output_index 3.
    assert!(report.plate_solutions[3].result.is_err());
    let last_err = report
        .plate_solutions
        .iter()
        .rposition(|ws| ws.result.is_err())
        .unwrap();
    let first_ok_after = report.plate_solutions[last_err + 1..]
        .iter()
        .find_map(|ws| ws.result.as_ref().ok())
        .expect("at least one window after clouds should solve");
    assert!(!first_ok_after.hinted, "first ok after error must not be hinted");
}

#[test]
fn photometric_star_color_falls_back_per_window_without_a_jump() {
    use tlstack_core::StarColorMode;
    let (dir, paths, _) = plate_solve_sequence("starcolor", &[3, 4, 5], None);
    let mut cfg = plate_solve_test_config();
    cfg.astro.color_calibration_enabled = true;
    cfg.astro.star_color_mode = StarColorMode::Photometric;
    let report = process_sequence(&paths, &dir.join("out"), None, &[], &[], &cfg, None, |_| {}).unwrap();
    // Without a catalog the same settings run and use the catalog-free estimate.
    cfg.plate_solve = None;
    let without = process_sequence(&paths[..3], &dir.join("out2"), None, &[], &[], &cfg, None, |_| {}).unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(report.star_colors.len(), 8);
    for (color, solve) in report.star_colors.iter().zip(&report.plate_solutions) {
        assert_eq!(color.output_index, solve.output_index);
        let photometric = color.result.method == Some(StarColorMode::Photometric);
        assert_eq!(photometric, solve.result.is_ok(), "{color:?}");
    }
    assert!(report.plate_solutions.iter().any(|s| s.result.is_err()));
    for pair in report.star_colors.windows(2) {
        for c in 0..3 {
            let (a, b) = (pair[0].result.gain[c], pair[1].result.gain[c]);
            assert!((a - b).abs() < 0.08, "{pair:?}");
        }
    }
    assert_eq!(without.star_colors[0].result.method, Some(StarColorMode::CatalogFree));
}

#[test]
fn plate_solve_report_serialises() {
    let (dir, paths, _) = plate_solve_sequence("serde", &[], None);
    let out = dir.join("out");
    let cfg = plate_solve_test_config();
    let report = process_sequence(&paths, &out, None, &[], &[], &cfg, None, |_| {}).unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    let json = serde_json::to_string(&report.plate_solutions).unwrap();
    assert!(json.contains("\"center_ra_deg\""));
}

/// Stack 5 synthetic frames into one image. `edit` may change the frames and the settings.
/// Returns the report and the (never pre-created) output folder.
fn single_image_run(
    tag: &str,
    ref_index: Option<usize>,
    edit: impl FnOnce(&mut Vec<LinearImage>, &mut StackConfig),
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    on_progress: impl FnMut(tlstack_core::ProgressUpdate),
) -> (
    tlstack_core::Result<tlstack_core::RunReport>,
    std::path::PathBuf,
    Vec<std::path::PathBuf>,
    StackConfig,
) {
    let tmp = std::env::temp_dir().join(format!("tlstack_test_single_{tag}"));
    let _ = std::fs::remove_dir_all(&tmp);
    let in_dir = tmp.join("in");
    std::fs::create_dir_all(&in_dir).unwrap();
    let mut cfg = StackConfig::default();
    cfg.input_color = InputColorSpace::Linear;
    cfg.output_gamma = OutputGamma::Linear;
    cfg.single_image = Some(tlstack_core::SingleImageConfig {
        ref_index,
        file_stem: "stack_single".into(),
        allow_parts: false,
    });
    let mut frames = single_image_scene().frames;
    edit(&mut frames, &mut cfg);
    let paths: Vec<_> = frames
        .iter()
        .enumerate()
        .map(|(i, img)| {
            let p = in_dir.join(format!("img_{i:03}.tif"));
            save_image(img, &p, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
            p
        })
        .collect();
    let out = tmp.join("out");
    let res = process_sequence(&paths, &out, None, &[], &[], &cfg, cancel, on_progress);
    (res, out, paths, cfg)
}

fn single_image_scene() -> tlstack_core::synthetic::SyntheticSequence {
    generate_synthetic_sequence(&SyntheticSceneConfig {
        width: 240,
        height: 160,
        num_frames: 5,
        num_stars: 90,
        ..Default::default()
    })
}

fn files_in(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| rd.map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn single_image_combines_all_frames() {
    let (res, out, paths, mut cfg) = single_image_run("all", Some(2), |_, _| {}, None, |_| {});
    let report = res.unwrap();
    assert_eq!((report.output_frames, report.frames_combined), (1, 5));
    assert_eq!(files_in(&out), ["stack_single.tif"]);
    assert_eq!(report.output_paths, [out.join("stack_single.tif")]);

    // More frames, less noise: compare with the 3-frame window around the same reference.
    cfg.single_image = None;
    cfg.window_size = 3;
    let seq = process_sequence(&paths, &out.join("seq"), None, &[], &[], &cfg, None, |_| {}).unwrap();
    assert_eq!(seq.frames_combined, 0, "only single image runs report it");
    let scene = single_image_scene();
    let err = |p: &std::path::Path| {
        rmse_masked(&tiff_rgb(p), &scene.clean_reference, &scene.ground_truth_mask, true)
    };
    let (single, window) = (err(&report.output_paths[0]), err(&seq.output_paths[1]));
    assert!(single < window, "single {single:.5} vs window {window:.5}");
}

#[test]
fn single_image_reference_at_both_ends() {
    for r in [0usize, 4] {
        let (res, _, paths, mut cfg) =
            single_image_run(&format!("end{r}"), Some(r), |_, _| {}, None, |_| {});
        let report = res.unwrap();
        assert_eq!(report.frames_combined, 5);
        cfg.window_size = 5;
        let want = tlstack_core::preview_single_window(&paths, r, None, &[], &[], &cfg).unwrap();
        let got = tiff_rgb(&report.output_paths[0]).data;
        // The preview stacks with floats, the single image with whole numbers.
        let close = got.iter().zip(&want.stacked_image.data).filter(|(a, b)| a.abs_diff(**b) <= 2);
        let share = close.count() as f64 / got.len() as f64;
        println!("ref {r}: {share:.4} of the samples within 2");
        assert!(share >= 0.99, "ref {r}: {share}");
    }
}

#[test]
fn single_image_defaults_to_middle() {
    let run = |tag, r| {
        let res = single_image_run(tag, r, |_, _| {}, None, |_| {}).0.unwrap();
        tiff_rgb(&res.output_paths[0]).data
    };
    let middle = run("mid_none", None);
    assert_eq!(middle, run("mid_2", Some(2)));
    assert_ne!(middle, run("mid_1", Some(1)));
}

#[test]
fn a_video_without_ffmpeg_stops_before_any_work() {
    let dir = std::env::temp_dir().join("tlstack_test_no_ffmpeg");
    let _ = std::fs::remove_dir_all(&dir);
    let video = tlstack_core::VideoExportConfig {
        output_path: dir.join("v.mp4"),
        fps: 24,
        codec: tlstack_core::VideoCodec::H264Mp4,
        resolution: Default::default(),
        aspect: Default::default(),
        fit_mode: Default::default(),
        quality: Default::default(),
    };
    let mut cfg = StackConfig {
        video_export: Some(video),
        ffmpeg_exe: Some(dir.join("no_such_ffmpeg")),
        ..Default::default()
    };
    // The frames do not exist either: reading one would be another error.
    let frames: Vec<_> = (0..5).map(|i| dir.join(format!("{i}.tif"))).collect();
    let mut steps = 0;
    let res = process_sequence(&frames, &dir.join("out"), None, &frames, &[], &cfg, None, |_| steps += 1);
    assert!(matches!(res, Err(tlstack_core::TlError::FfmpegMissing)), "{:?}", res.err());
    assert_eq!(steps, 0);
    assert!(!dir.exists());

    let mut single = cfg.clone();
    single.single_image = Some(tlstack_core::SingleImageConfig {
        ref_index: None,
        file_stem: "one".into(),
        allow_parts: false,
    });
    assert!(single.video_program().unwrap().is_none(), "a single image has no video");

    assert!(cfg.write_sequence && cfg.leave_out_video_without_ffmpeg().unwrap());
    assert!(cfg.video_export.is_none(), "the sequence is still written");
    let mut only_video = StackConfig { write_sequence: false, ..single };
    only_video.single_image = None;
    assert!(matches!(only_video.leave_out_video_without_ffmpeg(), Err(tlstack_core::TlError::FfmpegMissing)));
    assert!(only_video.video_export.is_some());
}

#[test]
fn single_image_ignores_timelapse_outputs() {
    let (res, out, _, cfg) = single_image_run(
        "only",
        None,
        |_, cfg| {
            let dir = std::env::temp_dir().join("tlstack_test_single_only").join("out");
            cfg.write_sequence = true;
            cfg.video_export = Some(tlstack_core::VideoExportConfig {
                output_path: dir.join("v.mp4"),
                fps: 24,
                codec: tlstack_core::VideoCodec::H264Mp4,
                resolution: Default::default(),
                aspect: Default::default(),
                fit_mode: Default::default(),
                quality: Default::default(),
            });
            cfg.meteor_export = Some(tlstack_core::MeteorExportConfig {
                output_path: dir.join("m.tif"),
                sensitivity: tlstack_core::MeteorSensitivity::Medium,
                coord_mode: tlstack_core::MeteorCoordMode::Original,
            });
        },
        None,
        |_| {},
    );
    let report = res.unwrap();
    assert!(report.meteor_report.is_none());
    assert_eq!(files_in(&out), ["stack_single.tif"]);
    assert!(cfg.video_export.is_some(), "the caller's settings are not changed");

    let mut none = StackConfig::default();
    none.write_sequence = false;
    assert!(!none.has_output());
    none.single_image = cfg.single_image;
    assert!(none.has_output());
}

#[test]
fn single_image_does_not_overwrite() {
    let (res, out, paths, cfg) = single_image_run("twice", Some(0), |_, _| {}, None, |_| {});
    let first = res.unwrap().output_paths[0].clone();
    let before = std::fs::read(&first).unwrap();
    let again = process_sequence(&paths, &out, None, &[], &[], &cfg, None, |_| {}).unwrap();
    assert_eq!(again.output_paths, [out.join("stack_single_2.tif")]);
    assert_eq!(files_in(&out), ["stack_single.tif", "stack_single_2.tif"]);
    assert_eq!(std::fs::read(&first).unwrap(), before);
}

#[test]
fn single_image_counts_skipped_frames() {
    let blank_others = |frames: &mut Vec<LinearImage>, _: &mut StackConfig| {
        for i in [0, 1, 3, 4] {
            frames[i] = LinearImage::new_zeroed(240, 160);
        }
    };
    let (res, out, ..) = single_image_run("skipped", Some(2), blank_others, None, |_| {});
    let report = res.unwrap();
    assert_eq!((report.frames_combined, report.alignment_failures), (1, 4));
    assert_eq!(files_in(&out), ["stack_single.tif"]);
}

#[test]
fn single_image_starless_reference() {
    let blank_ref = |frames: &mut Vec<LinearImage>, _: &mut StackConfig| {
        frames[2] = LinearImage::new_zeroed(240, 160);
    };
    let report = single_image_run("starless", Some(2), blank_ref, None, |_| {}).0.unwrap();
    assert_eq!((report.passthrough_frames, report.frames_combined), (1, 1));
}

#[test]
fn single_image_rejects_bad_input() {
    let one_frame = |frames: &mut Vec<LinearImage>, _: &mut StackConfig| frames.truncate(1);
    let few = single_image_run("one", None, one_frame, None, |_| {}).0;
    assert!(matches!(few, Err(tlstack_core::TlError::InvalidConfig(_))), "{few:?}");
    let range = single_image_run("range", Some(5), |_, _| {}, None, |_| {}).0;
    assert!(matches!(range, Err(tlstack_core::TlError::InvalidConfig(_))), "{range:?}");
}

#[test]
fn single_image_progress_and_cancel() {
    let mut seen = Vec::new();
    single_image_run("progress", None, |_, _| {}, None, |p| {
        seen.push((p.stage, p.completed_outputs, p.total_outputs));
    })
    .0
    .unwrap();
    for k in 1..=5 {
        assert!(seen.contains(&(format!("Loading frame {k}/5"), k, 6)), "{seen:?}");
    }
    assert!(seen.contains(&("Stacking 5 frames".into(), 5, 6)), "{seen:?}");
    assert_eq!(seen.last().map(|s| (s.1, s.2)), Some((6, 6)));

    // Cancel while loading, and while the final stages run.
    for (tag, stage) in [("cancel_load", "Loading frame 2/5"), ("cancel_stack", "Stacking 5 frames")] {
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let set = flag.clone();
        let (res, out, ..) = single_image_run(tag, None, |_, _| {}, Some(flag), move |p| {
            if p.stage == stage {
                set.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        });
        assert!(matches!(res, Err(tlstack_core::TlError::Cancelled)), "{tag}: {res:?}");
        assert!(files_in(&out).is_empty(), "{tag} wrote a file");
    }
}

/// Run the frames of `single_image_run` twice more: in RAM, then forced into parts.
fn ram_and_parts(
    tag: &str,
    mask: Option<&SkyMask>,
    edit: impl FnOnce(&mut Vec<LinearImage>, &mut StackConfig),
) -> [tlstack_core::RunReport; 2] {
    let (_, out, paths, mut cfg) = single_image_run(tag, Some(2), edit, None, |_| {});
    cfg.single_image.as_mut().unwrap().allow_parts = true;
    [("ram", 1u64 << 50), ("parts", 0)].map(|(place, free)| {
        let out = out.join(place);
        let report = tlstack_core::sysinfo::with_free_memory_for_test(free, || {
            process_sequence(&paths, &out, mask, &[], &[], &cfg, None, |_| {})
        })
        .unwrap();
        assert_eq!(files_in(&out), ["stack_single.tif"], "{tag} {place}");
        report
    })
}

#[test]
fn single_image_in_parts_is_identical() {
    let mut mask = SkyMask::full_sky(240, 160);
    for (i, a) in mask.alpha.iter_mut().enumerate() {
        *a = ((130.0 - (i / 240) as f32) / 20.0).clamp(0.0, 1.0);
    }
    let blank = |frames: &mut Vec<LinearImage>, i: usize| {
        frames[i] = LinearImage::new_zeroed(240, 160);
    };
    let mode = tlstack_core::PassthroughMode::UnalignedBlend;
    let cases = [
        ("p_plain", ram_and_parts("p_plain", None, |_, _| {}), 5),
        ("p_mask", ram_and_parts("p_mask", Some(&mask), |_, _| {}), 5),
        ("p_skip", ram_and_parts("p_skip", None, |f, _| blank(f, 4)), 4),
        ("p_starless", ram_and_parts("p_starless", None, |f, _| blank(f, 2)), 1),
        (
            "p_blend",
            ram_and_parts("p_blend", Some(&mask), |f, cfg| {
                blank(f, 2);
                cfg.passthrough.mode = mode;
            }),
            5,
        ),
    ];
    for (tag, [ram, parts], combined) in cases {
        assert_eq!((ram.in_parts, parts.in_parts), (false, true), "{tag}");
        assert_eq!((ram.frames_combined, parts.frames_combined), (combined, combined), "{tag}");
        let bytes = |r: &tlstack_core::RunReport| std::fs::read(&r.output_paths[0]).unwrap();
        assert!(bytes(&ram) == bytes(&parts), "{tag}: files differ");
    }
}

#[test]
fn single_image_starless_blend_matches_preview() {
    let (res, _, paths, mut cfg) = single_image_run(
        "blend",
        Some(2),
        |f, cfg| {
            f[2] = LinearImage::new_zeroed(240, 160);
            cfg.passthrough.mode = tlstack_core::PassthroughMode::UnalignedBlend;
        },
        None,
        |_| {},
    );
    let report = res.unwrap();
    assert_eq!((report.passthrough_frames, report.frames_combined), (1, 5));
    cfg.window_size = 5;
    let want = tlstack_core::preview_single_window(&paths, 2, None, &[], &[], &cfg).unwrap();
    let got = tiff_rgb(&report.output_paths[0]).data;
    let close = got.iter().zip(&want.stacked_image.data).filter(|(a, b)| a.abs_diff(**b) <= 2);
    assert!(close.count() as f64 / got.len() as f64 >= 0.99);
}

#[test]
fn single_image_without_consent_is_refused() {
    let res = tlstack_core::sysinfo::with_free_memory_for_test(0, || {
        single_image_run("no_consent", None, |_, _| {}, None, |_| {})
    });
    assert!(
        matches!(res.0, Err(tlstack_core::TlError::NotEnoughMemory { frames: 5, .. })),
        "{:?}",
        res.0
    );
    assert!(!res.1.exists());
}

#[test]
fn single_image_parts_cancel_leaves_nothing() {
    for (tag, stage) in [
        ("p_cancel_load", "Loading frame 3/5"),
        ("p_cancel_stack", "Stacking 5 frames"),
    ] {
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let set = flag.clone();
        let mut folder_during_run = false;
        let out = std::env::temp_dir().join(format!("tlstack_test_single_{tag}")).join("out");
        let (res, ..) = tlstack_core::sysinfo::with_free_memory_for_test(0, || {
            let allow = |_: &mut Vec<LinearImage>, cfg: &mut StackConfig| {
                cfg.single_image.as_mut().unwrap().allow_parts = true;
            };
            single_image_run(tag, None, allow, Some(flag), |p| {
                if p.stage == stage {
                    folder_during_run = out.is_dir();
                    set.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            })
        });
        assert!(matches!(res, Err(tlstack_core::TlError::Cancelled)), "{tag}: {res:?}");
        assert!(folder_during_run, "{tag}: the temporary file was there");
        assert!(!out.exists(), "{tag} left something behind");
    }
}

#[test]
fn single_image_rejects_wrong_alignment() {
    let (w, h) = (1200usize, 800usize);
    let mut frames = generate_synthetic_sequence(&SyntheticSceneConfig {
        width: w as u32,
        height: h as u32,
        num_frames: 5,
        num_stars: 200,
        ..Default::default()
    })
    .frames;
    // Shuffle frame 4 in small tiles: as many stars as before, in other places.
    const TILE: usize = 40;
    let (cols, tiles) = (w / TILE, (w / TILE) * (h / TILE));
    let source = frames[4].clone();
    for t in 0..tiles {
        let from = (t * 367 + 101) % tiles;
        for y in 0..TILE {
            let at = |t: usize| (((t / cols) * TILE + y) * w + (t % cols) * TILE) * 3;
            let row = &source.data[at(from)..][..TILE * 3];
            frames[4].data[at(t)..][..TILE * 3].copy_from_slice(row);
        }
    }
    let swap = |f: &mut Vec<LinearImage>, _: &mut StackConfig| *f = frames;
    let report = single_image_run("wrong", Some(2), swap, None, |_| {}).0.unwrap();
    assert_eq!((report.frames_combined, report.alignment_failures), (4, 1));
}

/// Frames of a camera with a strongly distorting lens while the sky turns by `step_deg` per
/// frame, and the brightest stars of the middle frame.
fn distorted_sequence(count: usize, step_deg: f64) -> (Vec<LinearImage>, Vec<(f64, f64)>) {
    const W: usize = 1200;
    const H: usize = 800;
    let (focal, k1, k2) = (840.0, 0.60, -0.25);
    let half_diag = (W as f64).hypot(H as f64) / 2.0;
    let project = |v: [f64; 3]| -> Option<(f64, f64)> {
        if v[2] < 0.2 {
            return None;
        }
        // Same radial form as a lens profile: undistorted radius from the distorted one.
        let (u, w) = (v[0] / v[2] * focal, v[1] / v[2] * focal);
        let ru = u.hypot(w);
        let undistort = |rd: f64| {
            let q = (rd / half_diag).powi(2);
            rd * (1.0 + k1 * q + k2 * q * q)
        };
        let (mut lo, mut hi) = (0.0, half_diag * 1.1);
        if ru >= undistort(hi) {
            return None;
        }
        for _ in 0..50 {
            let mid = (lo + hi) / 2.0;
            if undistort(mid) < ru { lo = mid } else { hi = mid }
        }
        let g = if ru > 0.0 { lo / ru } else { 1.0 };
        Some((W as f64 / 2.0 + 9.0 + u * g, H as f64 / 2.0 - 6.0 + w * g))
    };
    let mut state = 0x1234_5678_9ABC_DEF1u64;
    let mut unit = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) as f64 / (1u64 << 53) as f64
    };
    let sky: Vec<([f64; 3], f64)> = (0..4000)
        .map(|_| {
            let (z, a) = (unit() * 2.0 - 1.0, unit() * std::f64::consts::TAU);
            let r = (1.0 - z * z).sqrt();
            ([r * a.cos(), r * a.sin(), z], 0.12 + 0.5 * unit().powi(3))
        })
        .collect();
    // The sky turns about a pole 50 degrees above the view.
    let pole = [0.0f64, -(50f64.to_radians().sin()), 50f64.to_radians().cos()];
    let turned = |v: [f64; 3], angle: f64| -> [f64; 3] {
        let (s, c) = angle.sin_cos();
        let dot = pole[0] * v[0] + pole[1] * v[1] + pole[2] * v[2];
        let cross = [
            pole[1] * v[2] - pole[2] * v[1],
            pole[2] * v[0] - pole[0] * v[2],
            pole[0] * v[1] - pole[1] * v[0],
        ];
        std::array::from_fn(|i| v[i] * c + cross[i] * s + pole[i] * dot * (1.0 - c))
    };
    let mut middle_stars = Vec::new();
    let frames = (0..count)
        .map(|k| {
            let angle = (k as f64 - (count / 2) as f64) * step_deg.to_radians();
            let mut light = vec![0.02f64; W * H];
            light.iter_mut().for_each(|v| *v += (unit() - 0.5) * 0.004);
            for &(v, peak) in &sky {
                let Some((x, y)) = project(turned(v, angle)) else { continue };
                if x < 6.0 || y < 6.0 || x > W as f64 - 7.0 || y > H as f64 - 7.0 {
                    continue;
                }
                if k == count / 2 && peak > 0.14 {
                    middle_stars.push((x, y));
                }
                for py in y as usize - 5..=y as usize + 5 {
                    for px in x as usize - 5..=x as usize + 5 {
                        let d2 = (px as f64 - x).powi(2) + (py as f64 - y).powi(2);
                        light[py * W + px] += peak * (-d2 / (2.0 * 1.2 * 1.2)).exp();
                    }
                }
            }
            let mut img = LinearImage::new_zeroed(W as u32, H as u32);
            for (px, v) in img.data.chunks_mut(3).zip(light) {
                px.fill(float_to_u16(v as f32));
            }
            img
        })
        .collect();
    (frames, middle_stars)
}

/// How much of their peak the stars within `radius` of the image corners keep, as a median.
fn corner_star_peaks(still: &LinearImage, frame: &LinearImage, stars: &[(f64, f64)]) -> f32 {
    let (w, h) = (still.width as f64, still.height as f64);
    let peak = |img: &LinearImage, x: f64, y: f64| {
        let (x, y) = (x.round() as u32, y.round() as u32);
        (y - 1..=y + 1)
            .flat_map(|y| (x - 1..=x + 1).map(move |x| (x, y)))
            .map(|(x, y)| img.get_rgb_f32(x, y)[1])
            .fold(0.0f32, f32::max)
            - 0.02
    };
    let mut kept: Vec<f32> = stars
        .iter()
        .filter(|(x, y)| x.min(w - x).hypot(y.min(h - y)) < 230.0)
        .map(|&(x, y)| peak(still, x, y) / peak(frame, x, y))
        .collect();
    assert!(kept.len() >= 8, "only {} corner stars", kept.len());
    kept.sort_by(f32::total_cmp);
    kept[kept.len() / 2]
}

#[test]
fn single_image_corners_stay_sharp_after_much_rotation() {
    let (frames, stars) = distorted_sequence(41, 0.6);
    let middle = frames[20].clone();
    let swap = |f: &mut Vec<LinearImage>, _: &mut StackConfig| *f = frames;
    let report = single_image_run("lens", Some(20), swap, None, |_| {}).0.unwrap();
    assert_eq!((report.frames_combined, report.alignment_failures), (41, 0));
    let still = tiff_rgb(&report.output_paths[0]);
    let kept = corner_star_peaks(&still, &middle, &stars);
    assert!(kept > 0.8, "corner stars keep {kept:.2} of their peak");
}

#[test]
fn single_image_measures_the_lens_before_loading() {
    let (frames, _) = distorted_sequence(12, 1.5);
    let swap = |f: &mut Vec<LinearImage>, _: &mut StackConfig| *f = frames;
    // The reference near one end: most frames to measure the lens from are on the other side.
    let [ram, parts] = ram_and_parts("lens_parts", None, swap);
    assert_eq!((ram.frames_combined, ram.alignment_failures), (12, 0));
    let (a, b) = (tiff_rgb(&ram.output_paths[0]), tiff_rgb(&parts.output_paths[0]));
    assert!(a.data == b.data, "the same image in RAM and in parts");
}

#[test]
fn single_image_lens_from_any_reference() {
    let (frames, _) = distorted_sequence(9, 1.5);
    let cloudy = LinearImage::new_zeroed(frames[0].width, frames[0].height);
    // (name, reference, a frame without stars, mesh on, frames read for the lens)
    for (tag, at, cloud, mesh, reads) in [
        ("lens_first", 0, None, true, 8),
        ("lens_last", 8, None, true, 8),
        ("lens_cloud", 4, Some(5), true, 8),
        ("lens_off", 4, None, false, 0),
    ] {
        let edit = |f: &mut Vec<LinearImage>, cfg: &mut StackConfig| {
            *f = frames.clone();
            if let Some(k) = cloud {
                f[k] = cloudy.clone();
            }
            cfg.align.enable_local_mesh = mesh;
        };
        let mut read = Vec::new();
        let report = single_image_run(tag, Some(at), edit, None, |p| {
            if p.stage.starts_with("Measuring the lens") {
                read.push(p.current_frame_name);
            }
        })
        .0
        .unwrap();
        let lost = cloud.is_some() as usize;
        assert_eq!((report.frames_combined, report.alignment_failures), (9 - lost, lost), "{tag}");
        assert_eq!(read.len(), reads, "{tag}: {read:?}");
        read.sort();
        read.dedup();
        assert_eq!(read.len(), reads, "{tag}: a frame was read twice");
        assert!(!read.contains(&format!("img_{at:03}.tif")), "{tag}: read the reference");
    }

    let odd_size = |f: &mut Vec<LinearImage>, _: &mut StackConfig| {
        *f = frames.clone();
        f[3] = LinearImage::new_zeroed(600, 400);
    };
    let res = single_image_run("lens_size", Some(4), odd_size, None, |_| {}).0;
    assert!(matches!(res, Err(tlstack_core::TlError::DimensionMismatch { .. })), "{res:?}");
}

#[test]
fn single_image_lens_progress_and_cancel() {
    let (frames, _) = distorted_sequence(12, 1.5);
    let mut seen: Vec<(String, usize)> = Vec::new();
    let all = frames.clone();
    let swap = |f: &mut Vec<LinearImage>, _: &mut StackConfig| *f = all;
    single_image_run("lens_progress", None, swap, None, |p| seen.push((p.stage, p.completed_outputs)))
        .0
        .unwrap();
    let measured: Vec<_> = seen.iter().filter(|s| s.0.starts_with("Measuring the lens")).collect();
    assert_eq!(measured.len(), 8, "{seen:?}");
    assert_eq!(*measured[7], ("Measuring the lens: frame 8/8".to_string(), 0));
    for k in 1..=12 {
        assert_eq!(seen.iter().filter(|s| s.0 == format!("Loading frame {k}/12")).count(), 1);
    }

    // The sky hardly moves: one frame is enough to tell that the lens cannot be measured.
    let (still_sky, _) = distorted_sequence(12, 0.02);
    let swap = |f: &mut Vec<LinearImage>, _: &mut StackConfig| *f = still_sky;
    let mut measured = 0;
    single_image_run("lens_still", None, swap, None, |p| {
        measured += p.stage.starts_with("Measuring the lens") as usize;
    })
    .0
    .unwrap();
    assert_eq!(measured, 1);

    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let set = flag.clone();
    let swap = |f: &mut Vec<LinearImage>, _: &mut StackConfig| *f = frames;
    let mut last = String::new();
    let (res, out, ..) = single_image_run("lens_cancel", None, swap, Some(flag), |p| {
        if p.stage == "Measuring the lens: frame 2/8" {
            set.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        last = p.stage;
    });
    assert!(matches!(res, Err(tlstack_core::TlError::Cancelled)), "{res:?}");
    assert_eq!(last, "Measuring the lens: frame 2/8");
    assert!(files_in(&out).is_empty());
}

fn fits_card(key: &str, value: f64) -> (String, tlstack_core::fits::FitsValue) {
    (key.into(), tlstack_core::fits::FitsValue::Float(value))
}

fn fits_text(key: &str, value: &str) -> (String, tlstack_core::fits::FitsValue) {
    (key.into(), tlstack_core::fits::FitsValue::Str(value.into()))
}

fn fits_test_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("tlstack_fits_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The synthetic sequence written as mono and as RGGB frames aligns and stacks.
#[test]
fn fits_sequence_stacks() {
    use tlstack_core::fits::write_fits;
    use tlstack_core::image_buf::CfaPattern;
    let seq = generate_synthetic_sequence(&SyntheticSceneConfig::default());
    for bayer in [false, true] {
        let dir = fits_test_dir(if bayer { "rggb" } else { "mono" });
        for (i, frame) in seq.frames.iter().enumerate() {
            let mut img = frame.clone();
            let w = img.width as usize;
            for (n, px) in img.data.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                let c = CfaPattern::Rggb.color_at((n % w) as u32, (n / w) as u32) as usize;
                *px = [px[if bayer { c } else { 1 }]; 3];
            }
            let extra = if bayer { vec![fits_text("BAYERPAT", "RGGB")] } else { vec![] };
            write_fits(&dir.join(format!("light_{i:03}.FIT")), &img, 1.0, &extra).unwrap();
        }
        let paths = tlstack_core::discover_frames_in_dir(&dir).unwrap();
        assert_eq!(paths.len(), seq.frames.len());
        let is_bayer = matches!(
            tlstack_core::decode_frame(&paths[0], InputColorSpace::Srgb).unwrap(),
            DecodedFrame::Bayer(_)
        );
        assert_eq!(is_bayer, bayer);
        let mut rms = Vec::new();
        let report = process_sequence(
            &paths,
            &dir.join("out"),
            Some(&seq.ground_truth_mask),
            &[],
            &[],
            &StackConfig::default(),
            None,
            |p| rms.push((p.rms_error_px, p.alignment_failures)),
        )
        .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(report.output_frames > 0);
        assert!(rms.iter().all(|&(r, failed)| r < 0.5 && failed == 0), "bayer {bayer}: {rms:?}");
    }
}

/// Frames of another size are refused like in any other sequence, whatever their format.
#[test]
fn fits_and_tiff_of_different_sizes_are_rejected() {
    let dir = fits_test_dir("mixed");
    let (a, b, c) = (dir.join("a.tif"), dir.join("b.fits"), dir.join("c.fits"));
    save_image(&LinearImage::new_zeroed(160, 120), &c, OutputFormat::Fits32, OutputGamma::Linear, 0.0).unwrap();
    save_image(&LinearImage::new_zeroed(160, 120), &a, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
    save_image(&LinearImage::new_zeroed(240, 180), &b, OutputFormat::Fits32, OutputGamma::Linear, 0.0).unwrap();
    let result = process_sequence(&[a, b, c], &dir.join("out"), None, &[], &[], &StackConfig::default(), None, |_| {});
    let _ = std::fs::remove_dir_all(&dir);
    assert!(matches!(result, Err(tlstack_core::TlError::DimensionMismatch { .. })), "{result:?}");
}

#[test]
fn fits_header_gives_optics_and_exposure() {
    use tlstack_core::fits::write_fits;
    use tlstack_core::{read_frame_meta, relative_ev, resolve_optics, OpticsOverride};
    let dir = fits_test_dir("meta");
    let metas: Vec<_> = [10.0, 40.0]
        .iter()
        .map(|&t| {
            let p = dir.join(format!("{t}.fits"));
            let extra = [
                fits_text("DATE-OBS", "2026-12-19T21:00:05.250"),
                fits_text("INSTRUME", "ZWO ASI2600MM"),
                fits_card("EXPTIME", t),
                fits_card("GAIN", 100.0),
                fits_card("FOCALLEN", 24.0),
                fits_card("XPIXSZ", 3.76),
            ];
            write_fits(&p, &LinearImage::new_zeroed(8, 8), 1.0, &extra).unwrap();
            read_frame_meta(&p).unwrap()
        })
        .collect();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(metas[0].datetime_original.as_deref(), Some("2026:12:19 21:00:05"));
    assert_eq!((metas[0].iso, metas[0].model.as_deref()), (None, Some("ZWO ASI2600MM")));
    let o = resolve_optics(&metas[0], &OpticsOverride::default(), 6248, 4176).unwrap();
    assert!((o.focal_length_mm - 24.0).abs() < 1e-4 && (o.pixel_pitch_um - 3.76).abs() < 1e-4);
    let huge = dir.join("huge.fits");
    std::fs::create_dir_all(&dir).unwrap();
    write_fits(&huge, &LinearImage::new_zeroed(8, 8), 1.0, &[fits_card("FOCALLEN", 1e40)]).unwrap();
    assert_eq!(read_frame_meta(&huge).unwrap().focal_length_mm, None);
    let _ = std::fs::remove_dir_all(&dir);
    let ev = relative_ev(&metas);
    assert!((ev[1].unwrap() - 2.0).abs() < 1e-5, "shutter time alone gives the ramp: {ev:?}");
}

/// Gamma and watermark do not touch FITS output; output EV does.
#[test]
fn fits_output_is_linear_without_watermark() {
    use tlstack_core::{save_image_with_watermark, LoadedWatermark, WatermarkConfig};
    let dir = fits_test_dir("linear");
    let mut img = LinearImage::new_zeroed(64, 48);
    img.data.iter_mut().enumerate().for_each(|(i, v)| *v = (i * 3) as u16);
    let logo = dir.join("logo.png");
    image::RgbaImage::from_pixel(16, 16, image::Rgba([255, 0, 0, 255])).save(&logo).unwrap();
    let wm = LoadedWatermark::load_from_path(&logo).unwrap();
    let cfg = WatermarkConfig { enabled: true, image_path: Some(logo), ..Default::default() };
    let p = dir.join("o.fits");
    let read = |ev: f32| {
        save_image_with_watermark(&img, &p, OutputFormat::Fits32, OutputGamma::Srgb, ev, Some((&wm, &cfg))).unwrap();
        let DecodedFrame::LinearRgb(back) = tlstack_core::decode_frame(&p, InputColorSpace::Srgb).unwrap() else {
            panic!("RGB expected")
        };
        back.data
    };
    assert_eq!(read(0.0), img.data);
    assert!(read(1.0).iter().zip(&img.data).all(|(&a, &b)| a as u32 == (b as u32 * 2).min(65535)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A FITS sequence solves from its own header, and the output carries the solution.
/// With `TLSTACK_KEEP_FITS=<folder>` one output stays there for a check with other software.
#[test]
fn fits_sequence_solves_and_writes_wcs() {
    use tlstack_core::fits::{read_fits_header, write_fits};
    use tlstack_core::platesolve::{vector_to_radec, SolveCamera};
    let (dir, paths, _) = plate_solve_sequence("fits", &[], None);
    let mut fits = Vec::new();
    for (k, p) in paths.iter().take(4).enumerate() {
        let DecodedFrame::LinearRgb(img) = tlstack_core::decode_frame(p, InputColorSpace::Linear).unwrap() else {
            panic!("RGB expected")
        };
        let extra = [
            fits_text("DATE-OBS", &format!("2026-12-19T21:{:02}:{:02}", k / 2, k % 2 * 30)),
            fits_card("FOCALLEN", 5.0),
            fits_card("XPIXSZ", 5.0),
        ];
        let out = dir.join(format!("light_{k}.fits"));
        write_fits(&out, &img, 1.0, &extra).unwrap();
        fits.push(out);
    }
    let mut cfg = plate_solve_test_config();
    cfg.plate_solve.as_mut().unwrap().optics = Default::default();
    cfg.output_format = OutputFormat::Fits32;
    cfg.orientation = tlstack_core::Orientation::from_degrees_and_flips(90, false, false);
    let report = process_sequence(&fits, &dir.join("out"), None, &[], &[], &cfg, None, |_| {}).unwrap();
    assert_eq!(report.plate_solutions.len(), 2);
    for (ws, out) in report.plate_solutions.iter().zip(&report.output_paths) {
        let sol = ws.result.as_ref().expect("window solves from the header optics");
        assert_eq!(sol.hinted, ws.output_index > 0, "DATE-OBS feeds the hint");
        let h = read_fits_header(out).unwrap();
        assert_eq!(h.get_str("CTYPE1"), Some("RA---TAN"));
        assert_eq!((h.get_i64("NAXIS1"), h.get_i64("NAXIS2")), (Some(800), Some(1200)));
        assert!((h.get_f64("CRVAL2").unwrap() - sol.center_dec_deg).abs() < 0.5);
    }
    if let Ok(keep) = std::env::var("TLSTACK_KEEP_FITS") {
        let sol = report.plate_solutions[0].result.as_ref().unwrap();
        let cam = SolveCamera { width: 1200, height: 800, focal_px: sol.focal_px, k1: 0.0, pp_shift: sol.pp_shift_px };
        // Sky positions of saved pixels (x right, y down), straight from the camera model.
        let truth: Vec<_> = [(0u32, 0u32), (799, 0), (0, 1199), (799, 1199), (200, 900)]
            .iter()
            .map(|&(x, y)| {
                let (sx, sy) = cfg.orientation.dst_to_src_px(x, y, 1200, 800);
                let v = sol.rotation_matrix() * nalgebra::Vector3::from(cam.ray(sx as f64, sy as f64));
                let (ra, dec) = vector_to_radec(v.into());
                (x, y, ra, dec)
            })
            .collect();
        std::fs::copy(&report.output_paths[0], std::path::Path::new(&keep).join("wcs.fits")).unwrap();
        std::fs::write(std::path::Path::new(&keep).join("wcs.json"), serde_json::to_string(&truth).unwrap()).unwrap();
        cfg.output_format = OutputFormat::Tiff16;
        cfg.output_gamma = OutputGamma::Linear;
        let tif = process_sequence(&fits, &dir.join("tif"), None, &[], &[], &cfg, None, |_| {}).unwrap();
        std::fs::copy(&tif.output_paths[0], std::path::Path::new(&keep).join("wcs.tif")).unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 3 frames of 160 x 120 px with a gradient, written to a new folder of the temp directory.
fn crop_scene(tag: &str) -> (std::path::PathBuf, Vec<std::path::PathBuf>, StackConfig) {
    let tmp = std::env::temp_dir().join(format!("tlstack_test_crop_{tag}"));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let mut img = LinearImage::new_zeroed(160, 120);
    for (i, px) in img.data.chunks_mut(3).enumerate() {
        let (x, y) = ((i % 160) as u16, (i / 160) as u16);
        px.copy_from_slice(&[2000 + x * 90, 3000 + y * 110, 4000 + (x ^ y) * 60]);
    }
    let paths = (0..3)
        .map(|i| {
            let p = tmp.join(format!("f_{i}.tif"));
            save_image(&img, &p, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
            p
        })
        .collect();
    let mut cfg = StackConfig::default();
    cfg.window_size = 1;
    cfg.input_color = InputColorSpace::Linear;
    cfg.output_gamma = OutputGamma::Linear;
    cfg.orientation = tlstack_core::Orientation::from_degrees_and_flips(90, false, false);
    cfg.develop.enabled = true;
    cfg.develop.dehaze = 40.0;
    cfg.develop.clarity = 30.0;
    (tmp, paths, cfg)
}

const TEST_CROP: tlstack_core::CropRect = tlstack_core::CropRect { x: 0.25, y: 0.0, w: 0.5, h: 0.75 };

#[test]
fn a_cropped_frame_is_the_same_part_of_the_whole_one() {
    let (tmp, paths, mut cfg) = crop_scene("frames");
    let run = |cfg: &StackConfig, name: &str| {
        let rep = process_sequence(&paths, &tmp.join(name), None, &[], &[], cfg, None, |_| {}).unwrap();
        tiff_rgb(&rep.output_paths[0])
    };
    let full = run(&cfg, "full");
    assert_eq!((full.width, full.height), (120, 160));
    cfg.crop.rect = Some(TEST_CROP);
    let part = cfg.crop.pixels((160, 120), cfg.orientation).unwrap();
    assert_eq!((part.w, part.h), (90, 80));
    let cropped = run(&cfg, "cropped");
    assert_eq!((cropped.width, cropped.height), (part.w, part.h));
    assert!(cropped.data == part.cut(&full).data, "colours must not depend on the crop");

    // The watermark sits in the corner of the crop.
    let logo = tmp.join("logo.png");
    image::RgbaImage::from_pixel(20, 10, image::Rgba([255, 255, 255, 255])).save(&logo).unwrap();
    cfg.watermark = tlstack_core::WatermarkConfig {
        enabled: true,
        image_path: Some(logo),
        scale_pct: 20.0,
        anchor: tlstack_core::WatermarkAnchor::BottomRight,
        offset_x_pct: 0.0,
        offset_y_pct: 0.0,
        opacity: 1.0,
    };
    let marked = run(&cfg, "marked");
    assert!(*marked.data.last().unwrap() > 60000 && marked.data[0] == cropped.data[0]);
    cfg.watermark.enabled = false;

    cfg.single_image = Some(tlstack_core::SingleImageConfig {
        ref_index: None,
        file_stem: "one".into(),
        allow_parts: false,
    });
    let single = run(&cfg, "single");
    assert_eq!((single.width, single.height), (part.w, part.h));
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn a_cropped_video_has_the_size_of_the_crop() {
    use std::process::Command;
    let missing = |name: &str| Command::new(name).arg("-version").output().is_err();
    if missing("ffmpeg") || missing("ffprobe") {
        eprintln!("Skipping cropped video test: ffmpeg or ffprobe not found on PATH");
        return;
    }
    let (tmp, paths, mut cfg) = crop_scene("video");
    cfg.crop.rect = Some(TEST_CROP);
    cfg.write_sequence = false;
    let video = tmp.join("v.mp4");
    cfg.video_export = Some(tlstack_core::pipeline::VideoExportConfig {
        output_path: video.clone(),
        fps: 24,
        codec: tlstack_core::VideoCodec::H264Mp4,
        resolution: tlstack_core::VideoResolution::Original,
        aspect: tlstack_core::VideoAspect::Original,
        fit_mode: tlstack_core::VideoFitMode::Crop,
        quality: tlstack_core::VideoQuality::Balanced,
    });
    process_sequence(&paths, &tmp.join("out"), None, &[], &[], &cfg, None, |_| {}).unwrap();
    let probe = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height", "-of", "csv=p=0"])
        .arg(&video)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&probe.stdout).trim(), "90,80");
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn source_photos_are_never_overwritten() {
    use tlstack_core::pipeline::VideoExportConfig;
    use tlstack_core::{MeteorCoordMode, MeteorExportConfig, MeteorSensitivity, SingleImageConfig, TlError};

    let tmp = std::env::temp_dir().join(format!("tlstack_test_no_overwrite_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let in_dir = tmp.join("frames");
    let other_dir = tmp.join("out");
    let dark_dir = tmp.join("darks");
    std::fs::create_dir_all(&in_dir).unwrap();
    std::fs::create_dir_all(&other_dir).unwrap();
    std::fs::create_dir_all(&dark_dir).unwrap();

    let syn = generate_synthetic_sequence(&SyntheticSceneConfig {
        width: 120,
        height: 80,
        num_frames: 4,
        num_stars: 40,
        ..Default::default()
    });
    let mut paths = Vec::new();
    let mut before = Vec::new();
    for (i, img) in syn.frames.iter().enumerate() {
        let p = in_dir.join(format!("IMG_{:05}.tif", i + 1));
        save_image(img, &p, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
        before.push(std::fs::read(&p).unwrap());
        paths.push(p);
    }

    let mut cfg = StackConfig::default();
    cfg.window_size = 3;
    cfg.stride = 1;
    cfg.input_color = InputColorSpace::Linear;
    cfg.output_gamma = OutputGamma::Linear;
    cfg.output_format = OutputFormat::Tiff16;
    cfg.output_prefix = "IMG_".into();

    let err = process_sequence(&paths, &in_dir, None, &[], &[], &cfg, None, |_| {}).unwrap_err();
    assert!(matches!(err, TlError::WouldReplaceSource { .. }), "{err:?}");
    for (p, bytes) in paths.iter().zip(&before) {
        assert_eq!(&std::fs::read(p).unwrap(), bytes);
    }

    let spelled = in_dir.join("..").join("frames");
    let err = process_sequence(&paths, &spelled, None, &[], &[], &cfg, None, |_| {}).unwrap_err();
    assert!(matches!(err, TlError::WouldReplaceSource { .. }), "{err:?}");

    let dark = other_dir.join("IMG_00001.tif");
    save_image(&syn.frames[0], &dark, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
    let dark_bytes = std::fs::read(&dark).unwrap();
    let err = process_sequence(&paths, &other_dir, None, std::slice::from_ref(&dark), &[], &cfg, None, |_| {}).unwrap_err();
    assert!(matches!(err, TlError::WouldReplaceSource { .. }), "{err:?}");
    assert_eq!(std::fs::read(&dark).unwrap(), dark_bytes);
    std::fs::remove_file(&dark).unwrap();

    let mut video_cfg = cfg.clone();
    video_cfg.write_sequence = false;
    video_cfg.video_export = Some(VideoExportConfig {
        output_path: paths[0].clone(),
        fps: 24,
        codec: tlstack_core::VideoCodec::H264Mp4,
        resolution: tlstack_core::VideoResolution::Original,
        aspect: tlstack_core::VideoAspect::Original,
        fit_mode: tlstack_core::VideoFitMode::Crop,
        quality: tlstack_core::VideoQuality::Balanced,
    });
    let err = process_sequence(&paths, &other_dir, None, &[], &[], &video_cfg, None, |_| {}).unwrap_err();
    assert!(matches!(err, TlError::WouldReplaceSource { .. }), "{err:?}");

    let mut meteor_cfg = cfg.clone();
    meteor_cfg.write_sequence = false;
    meteor_cfg.meteor_export = Some(MeteorExportConfig {
        output_path: paths[1].clone(),
        sensitivity: MeteorSensitivity::Medium,
        coord_mode: MeteorCoordMode::Original,
    });
    let err = process_sequence(&paths, &other_dir, None, &[], &[], &meteor_cfg, None, |_| {}).unwrap_err();
    assert!(matches!(err, TlError::WouldReplaceSource { .. }), "{err:?}");

    let report = process_sequence(&paths, &other_dir, None, &[], &[], &cfg, None, |_| {}).unwrap();
    assert_eq!(report.output_frames, 2);

    let mut prefix_cfg = cfg.clone();
    prefix_cfg.output_prefix = "stacked_".into();
    let report = process_sequence(&paths, &in_dir, None, &[], &[], &prefix_cfg, None, |_| {}).unwrap();
    assert_eq!(report.output_frames, 2);

    assert!(cfg.writes_among_sources(&paths, &in_dir));
    assert!(cfg.writes_among_sources(&paths, &spelled));
    assert!(!cfg.writes_among_sources(&paths, &other_dir));
    let mut no_seq = cfg.clone();
    no_seq.write_sequence = false;
    assert!(!no_seq.writes_among_sources(&paths, &in_dir));
    let mut single = cfg.clone();
    single.single_image = Some(SingleImageConfig {
        ref_index: None,
        file_stem: "one".into(),
        allow_parts: false,
    });
    assert!(!single.writes_among_sources(&paths, &in_dir));

    let _ = std::fs::remove_dir_all(&tmp);
}
