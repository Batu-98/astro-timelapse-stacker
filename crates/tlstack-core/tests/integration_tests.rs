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
    use tlstack_core::process_memory_mb;

    let mem = process_memory_mb().expect("process_memory_mb should return memory stats on host OS");
    assert!(mem.rss_mb > 0.5 && mem.peak_rss_mb >= mem.rss_mb);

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
                assert!(p.rss_mb.unwrap_or(0.0) > 0.5);
                assert!(p.eta_secs.is_some());
            }
        },
    )
    .unwrap();

    assert_eq!(progress_seen, 3);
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
    for chunk in solid.data.chunks_exact_mut(3) {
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
