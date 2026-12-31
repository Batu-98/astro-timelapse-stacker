use super::*;

fn flat_image(value: u16) -> LinearImage {
    let mut img = LinearImage::new_zeroed(8, 4);
    img.data.fill(value);
    img
}

#[test]
fn proxy_cache_never_serves_a_previous_frame() {
    let mut app = TlStackApp::new_for_test();
    app.input_frames = vec![PathBuf::from("a.tif"), PathBuf::from("b.tif")];
    app.current_frame_idx = 0;
    app.tx.send(WorkerMsg::FrameLoaded { session_id: app.session_id, index: 0, image: flat_image(100) }).unwrap();
    app.poll_messages(&egui::Context::default());
    assert_eq!(app.current_oriented_proxy().unwrap().data[0], 100);

    // The user moves to frame 1; a refresh fires while frame 0 is still on screen.
    app.current_frame_idx = 1;
    assert_eq!(app.current_oriented_proxy().unwrap().data[0], 100);
    // Frame 1 arrives: the proxy must show it, not the entry cached during the load.
    app.tx.send(WorkerMsg::FrameLoaded { session_id: app.session_id, index: 1, image: flat_image(200) }).unwrap();
    app.poll_messages(&egui::Context::default());
    assert_eq!(app.current_oriented_proxy().unwrap().data[0], 200);
}

#[test]
fn proxy_cache_follows_a_rerun_preview_and_hits_on_orientation_change() {
    let mut app = TlStackApp::new_for_test();
    let preview = |v: u16| WorkerMsg::PreviewDone {
        session_id: 1,
        index: 0,
        input_color: InputColorSpace::Srgb,
        result: Ok(tlstack_core::pipeline::PreviewResult {
            meteors: None,
            scan_mask: None,
            reference_image: flat_image(v),
            stacked_image: flat_image(v + 1),
            reference_stars: Vec::new(),
            avg_inliers: 0,
            avg_rms_px: 0.0,
            alignment_failures: 0,
            elapsed_secs: 0.0,
            passthrough: false,
            compute_backend_used: "CPU".to_string(),
            gpu_fallback_warning: None,
            star_color_refs: None,
            corrected_image: None,
            star_correction: None,
        }),
    };
    app.tx.send(preview(10)).unwrap();
    app.poll_messages(&egui::Context::default());
    assert_eq!(app.current_oriented_proxy().unwrap().data[0], 10);
    assert_eq!(app.stacked_oriented_proxy().unwrap().data[0], 11);

    // Same frame, same dimensions, different pixels: both sides must update.
    app.tx.send(preview(50)).unwrap();
    app.poll_messages(&egui::Context::default());
    assert_eq!(app.current_oriented_proxy().unwrap().data[0], 50);
    assert_eq!(app.stacked_oriented_proxy().unwrap().data[0], 51);

    // Rotating reuses the cached downsample (upstream is not recomputed)...
    let before = app.stage_cache.stats();
    app.cfg.orientation.rotate_cw();
    let rotated = app.stacked_oriented_proxy().unwrap();
    assert_eq!((rotated.width, rotated.height), (4, 8));
    let after = app.stage_cache.stats();
    assert_eq!(after.hits, before.hits + 1);
    // ...and asking again is a pure hit on the oriented entry.
    app.stacked_oriented_proxy().unwrap();
    assert_eq!(app.stage_cache.stats().hits, after.hits + 1);
    assert_eq!(app.stage_cache.stats().misses, after.misses);
}

/// Whether interactive-speed budgets are asserted. They are release-build figures for a
/// developer machine: unoptimised builds are several times slower, and shared CI
/// runners (which set `CI`) are too uneven, so there the times are only printed.
fn timing_budgets_enforced() -> bool {
    !cfg!(debug_assertions) && std::env::var_os("CI").is_none()
}

/// A star field the astro stage has something to do with.
fn starry_image() -> LinearImage {
    let (w, h) = (320u32, 240u32);
    let mut img = LinearImage::new_zeroed(w, h);
    for y in 0..h {
        for x in 0..w {
            let mut v = 0.05f32;
            for gy in 0..5u32 {
                for gx in 0..7u32 {
                    let (cx, cy) = (30.0 + gx as f32 * 43.0, 30.0 + gy as f32 * 45.0);
                    let d2 = (x as f32 - cx).powi(2) + (y as f32 - cy).powi(2);
                    v += 0.3 * (-d2 / (2.0 * 1.6 * 1.6)).exp();
                }
            }
            img.set_rgb_f32(x, y, [v, v * 0.8, v * 0.6]);
        }
    }
    img
}

#[test]
fn astro_stage_shows_in_the_stacked_proxy_and_is_cached_across_orientation() {
    let mut app = TlStackApp::new_for_test();
    app.stacked_preview = Some(starry_image());
    app.stacked_preview_gen = 1;
    let plain = app.stacked_oriented_proxy().unwrap();

    app.cfg.astro.star_reduction_enabled = true;
    app.cfg.astro.star_reduction_strength = 1.0;
    let reduced = app.stacked_oriented_proxy().unwrap();
    assert!(reduced.data != plain.data, "astro settings must change the preview");

    // Same settings again: served from the cache, bit-identical.
    let hits = app.stage_cache.stats().hits;
    let again = app.stacked_oriented_proxy().unwrap();
    assert!(Arc::ptr_eq(&reduced, &again));
    assert_eq!(app.stage_cache.stats().hits, hits + 1);

    // Turning the image reuses the astro result instead of recomputing it.
    app.cfg.orientation.rotate_cw();
    let turned = app.stacked_oriented_proxy().unwrap();
    assert_eq!((turned.width, turned.height), (reduced.height, reduced.width));
    assert!(turned.data == app.cfg.orientation.apply_to_image(&reduced).data);

    // A different setting is a different image; switching everything off restores the plain proxy.
    app.cfg.orientation = Orientation::IDENTITY;
    app.cfg.astro.star_reduction_strength = 0.3;
    let lighter = app.stacked_oriented_proxy().unwrap();
    assert!(lighter.data != reduced.data);

    // The texture path uses the same image, on the Proxy and on a full-resolution Refresh.
    app.preview_exposure = 0.0;
    let shown = app.build_stacked_preview_rgb(&starry_image(), 4096, None);
    assert!(shown.2 == lighter.to_srgb_u8_preview(4096, 0.0).2);
    app.preview_full_res = true;
    assert!(app.build_stacked_preview_rgb(&starry_image(), 4096, None).2 == shown.2);
    app.preview_full_res = false;
    app.cfg.astro.star_reduction_enabled = false;
    assert!(app.stacked_oriented_proxy().unwrap().data == plain.data);

    // The sky mask is part of the key: masking the stars out leaves them untouched.
    app.cfg.astro.star_reduction_enabled = true;
    app.sky_mask = Some(SkyMask::empty(320, 240));
    app.mask_tex_dirty = true;
    assert!(app.stacked_oriented_proxy().unwrap().data == plain.data);
}

/// 1600 px proxy with a gradient and some structure, like a real preview frame.
fn proxy_sized_image() -> LinearImage {
    let (w, h) = (1600u32, 1067u32);
    let mut img = LinearImage::new_zeroed(w, h);
    for (i, px) in img.data.chunks_mut(3).enumerate() {
        let (x, y) = ((i as u32 % w) as f32, (i as u32 / w) as f32);
        let v = 0.02 + 0.6 * (x / w as f32) * (y / h as f32) + 0.02 * ((x * 0.37).sin() * (y * 0.29).cos());
        let v = (v.clamp(0.0, 1.0) * 65535.0) as u16;
        px[0] = v;
        px[1] = (v as f32 * 0.9) as u16;
        px[2] = (v as f32 * 0.8) as u16;
    }
    img
}

#[test]
fn develop_shows_in_both_previews_and_follows_the_master_switch() {
    let mut app = TlStackApp::new_for_test();
    app.preview_exposure = 0.0;
    let img = starry_image();
    app.stacked_preview_gen = 1;
    let plain_cur = app.build_preview_rgb(StageId::DecodedProxy, 1, &img, 4096, None);
    let plain_stk = app.build_stacked_preview_rgb(&img, 4096, None);

    app.cfg.develop.enabled = true;
    app.cfg.develop.exposure = 1.0;
    app.cfg.develop.clarity = 40.0;
    app.cfg.develop.curves.rgb = CurvePoints(vec![[0.0, 0.0], [0.4, 0.55], [1.0, 1.0]]);
    let dev_cur = app.build_preview_rgb(StageId::DecodedProxy, 1, &img, 4096, None);
    let dev_stk = app.build_stacked_preview_rgb(&img, 4096, None);
    let mean = |v: &[u8]| v.iter().map(|b| *b as f64).sum::<f64>() / v.len() as f64;
    assert!(mean(&dev_cur.2) > mean(&plain_cur.2) * 1.2, "current frame must be developed");
    assert!(mean(&dev_stk.2) > mean(&plain_stk.2) * 1.2, "stacked frame must be developed");
    assert!(app.develop_bases[0].is_some() && app.develop_bases[1].is_some());

    // What the preview shows is what the export stage produces.
    let mut expected = img.clone();
    apply_develop(&mut expected, &app.cfg.develop, None);
    assert!(dev_stk.2 == expected.to_srgb_u8_preview(4096, 0.0).2);

    // The planes Clarity needs follow the Dehaze slider.
    for dehaze in [40.0, 80.0, 0.0] {
        app.cfg.develop.dehaze = dehaze;
        let shown = app.build_stacked_preview_rgb(&img, 4096, None).2;
        let mut want = img.clone();
        apply_develop(&mut want, &app.cfg.develop, None);
        assert!(shown == want.to_srgb_u8_preview(4096, 0.0).2, "dehaze {dehaze}");
    }

    // And the Stretch sliders.
    let before_stretch = app.cfg.develop.clone();
    app.cfg.develop.sky_level = 0.03;
    for (stretch, sky_black) in [(30.0, 0.0), (30.0, 60.0), (70.0, 60.0)] {
        (app.cfg.develop.stretch, app.cfg.develop.sky_black) = (stretch, sky_black);
        let shown = app.build_stacked_preview_rgb(&img, 4096, None).2;
        let mut want = img.clone();
        apply_develop(&mut want, &app.cfg.develop, None);
        assert!(shown == want.to_srgb_u8_preview(4096, 0.0).2, "stretch {stretch}, black {sky_black}");
    }
    app.cfg.develop = before_stretch;

    // Develop runs before orientation in the export; the preview may run it after.
    app.cfg.orientation.rotate_cw();
    let turned = app.build_stacked_preview_rgb(&img, 4096, None);
    let want = app.cfg.orientation.apply_to_image(&expected).to_srgb_u8_preview(4096, 0.0);
    assert_eq!((turned.0, turned.1), (want.0, want.1));
    assert!(turned.2 == want.2, "develop must commute with orientation");
    app.cfg.orientation = Orientation::IDENTITY;

    // Full-resolution Refresh shows the same stage.
    app.preview_full_res = true;
    assert!(app.build_stacked_preview_rgb(&img, 4096, None).2 == dev_stk.2);
    assert!(app.build_preview_rgb(StageId::DecodedProxy, 1, &img, 4096, None).2 == dev_cur.2);
    app.preview_full_res = false;

    // Master switch off: exactly the undeveloped preview, values kept.
    app.cfg.develop.enabled = false;
    assert!(app.build_preview_rgb(StageId::DecodedProxy, 1, &img, 4096, None).2 == plain_cur.2);
    assert!(app.build_stacked_preview_rgb(&img, 4096, None).2 == plain_stk.2);
    assert_eq!(app.cfg.develop.exposure, 1.0);
}

/// Roadmap criterion: dragging a slider or a curve point redraws a 1600 px proxy in < 40 ms.
#[test]
fn slider_and_curve_drag_on_the_proxy_stays_under_40_ms() {
    let mut app = TlStackApp::new_for_test();
    app.compute.proxy_max_dim = 1600;
    let img = proxy_sized_image();
    app.cfg.develop.enabled = true;
    app.cfg.develop.contrast = 25.0;
    app.cfg.develop.shadows = 30.0;
    app.cfg.develop.clarity = 30.0;
    app.cfg.develop.texture = 20.0;
    app.cfg.develop.vibrance = 20.0;
    // First draw builds the proxy and the blurred planes; a drag only repeats what follows.
    let _ = app.build_preview_rgb(StageId::DecodedProxy, 1, &img, 4096, None);
    let mut best = f64::MAX;
    for step in 0..12 {
        app.cfg.develop.exposure = 0.1 * step as f32;
        app.cfg.develop.curves.rgb = CurvePoints(vec![[0.0, 0.0], [0.4, 0.45 + 0.01 * step as f32], [1.0, 1.0]]);
        let t = std::time::Instant::now();
        let out = app.build_preview_rgb(StageId::DecodedProxy, 1, &img, 4096, None);
        best = best.min(t.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(out.0, 1600);
    }
    eprintln!("develop proxy redraw (1600 px, curve + sliders + local tools): best {best:.1} ms");
    if timing_budgets_enforced() {
        assert!(best < 40.0, "proxy redraw took {best:.1} ms");
    }
}

#[test]
fn sidecar_is_loaded_with_the_folder_and_saved_only_on_request() {
    let dir = temp_frames_dir("sidecar", &["a1.png", "a2.png", "a3.png"]);
    let mut develop = DevelopConfig { enabled: true, contrast: 30.0, ..Default::default() };
    develop.curves.blue = CurvePoints(vec![[0.0, 0.0], [0.5, 0.4], [1.0, 1.0]]);
    let mut side = Sidecar { develop, ..Default::default() };
    side.keyframes.exif_compensation = true;
    side.keyframes.set(Keyframe { frame: "a1.png".into(), exposure: 0.0, ..Default::default() });
    side.keyframes.set(Keyframe { frame: "a3.png".into(), exposure: 2.0, ..Default::default() });
    side.save_for_dir(&dir).unwrap();
    let source_before = std::fs::read(dir.join("a2.png")).unwrap();

    // Opening the folder applies the sidecar, whatever was set before.
    let mut app = TlStackApp::new_for_test();
    app.cfg.develop.saturation = 50.0;
    app.load_input_dir(dir.clone());
    assert_eq!(app.input_frames.len(), 3, "the sidecar is not mistaken for a frame");
    assert!(app.cfg.develop.enabled && app.cfg.develop.contrast == 30.0);
    assert_eq!(app.cfg.develop.saturation, 0.0);
    assert_eq!(app.cfg.develop.curves.blue, side.develop.curves.blue);
    assert!(app.cfg.keyframes.exif_compensation);
    assert_eq!(app.cfg.keyframes.keyframes.len(), 2);
    // The middle frame is selected: its sliders show the interpolated value.
    assert_eq!(app.current_frame_idx, 1);
    assert!((app.cfg.develop.exposure - 1.0).abs() < 1e-3, "{}", app.cfg.develop.exposure);
    assert!(!app.sidecar_is_unsaved(), "scrubbing between keyframes is not an edit");
    // The run gets the keyframes although presets do not carry them.
    assert_eq!(app.build_effective_config().keyframes, app.cfg.keyframes);
    assert_eq!(app.build_effective_config().develop, app.cfg.develop);

    // Scrubbing follows the ramp; editing a keyed value pins a keyframe on this frame.
    app.select_frame(2);
    assert!((app.cfg.develop.exposure - 2.0).abs() < 1e-3);
    app.select_frame(1);
    let before = app.cfg.develop.clone();
    app.cfg.develop.exposure = 0.25;
    app.on_develop_edited(&before);
    assert!(app.cfg.keyframes.has("a2.png"));
    assert!(app.sidecar_is_unsaved());
    // A non-keyed slider does not create keyframes.
    app.select_frame(0);
    let before = app.cfg.develop.clone();
    app.cfg.develop.contrast = 10.0;
    app.on_develop_edited(&before);
    assert_eq!(app.cfg.keyframes.keyframes.len(), 3);

    // Rescanning the folder keeps unsaved edits; nothing is written until Save.
    app.load_input_dir(dir.clone());
    assert_eq!(app.cfg.develop.contrast, 10.0);
    assert_eq!(app.cfg.keyframes.keyframes.len(), 3);
    assert_eq!(Sidecar::load_for_dir(&dir).unwrap().unwrap(), side);
    app.save_sidecar();
    let stored = Sidecar::load_for_dir(&dir).unwrap().unwrap();
    assert_eq!(stored.keyframes.keyframes.len(), 3);
    assert_eq!(stored.develop.contrast, 10.0);
    assert!(!app.sidecar_is_unsaved());
    assert_eq!(std::fs::read(dir.join("a2.png")).unwrap(), source_before, "frames are never written");

    // A stacking preset changes neither the look nor the keyframes.
    app.apply_stack_preset(&StackPreset::builtin_presets()[0]);
    assert_eq!(app.cfg.develop.contrast, 10.0);
    assert_eq!(app.cfg.keyframes.keyframes.len(), 3);
    assert!(!app.preset_is_modified());

    // Another folder without a sidecar keeps the look but not this sequence's keyframes.
    let other = temp_frames_dir("sidecar_other", &["b1.png", "b2.png"]);
    app.load_input_dir(other.clone());
    assert!(app.cfg.keyframes.keyframes.is_empty());
    assert_eq!(app.cfg.develop.contrast, 10.0);
    assert!(!sidecar_path_for_dir(&other).exists());

    // Queueing the first folder picks up its own sidecar.
    app.add_folders_to_queue(vec![dir.clone()]);
    assert_eq!(app.batch_queue.last().unwrap().cfg.keyframes.keyframes.len(), 3);

    // The look survives a restart through the persisted state.
    let json = serde_json::to_string(&app.to_persisted_state()).unwrap();
    let saved: PersistedGuiState = serde_json::from_str(&json).unwrap();
    let mut restored = TlStackApp::new_for_test();
    restored.restore_persisted(saved);
    assert_eq!(restored.cfg.develop, app.cfg.develop);
    assert!(restored.cfg.keyframes.exif_compensation);
}

#[test]
fn missing_calibration_frames_of_the_last_run_are_reported() {
    let darks = temp_frames_dir("restore_darks", &["d1.png", "d2.png"]);
    let flats = temp_frames_dir("restore_flats", &[]);
    let mut saved = TlStackApp::new_for_test().to_persisted_state();
    saved.last_dark_dir = Some(darks.clone());
    saved.last_flat_dir = Some(flats.clone());
    let mut app = TlStackApp::new_for_test();
    app.restore_persisted(saved);

    assert_eq!((app.dark_frames.len(), app.dark_dir.as_ref()), (2, Some(&darks)));
    assert!(app.flat_frames.is_empty() && app.flat_dir.is_none());
    let warnings: Vec<_> = app.toasts.visible().iter().filter(|t| t.kind == ToastKind::Warning).collect();
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].text.contains("No flat frames") && warnings[0].text.contains(&flats.display().to_string()));

    // A folder that is gone, for example on an unplugged drive.
    let mut saved = TlStackApp::new_for_test().to_persisted_state();
    saved.last_dark_dir = Some(darks.join("gone"));
    let mut app = TlStackApp::new_for_test();
    app.restore_persisted(saved);
    assert!(app.toasts.visible().iter().any(|t| t.text.contains("No dark frames")));
}

#[test]
fn keyframes_follow_the_exported_frames_and_survive_reset_and_bad_sidecars() {
    let dir = temp_frames_dir("kf_excluded", &["a1.png", "a2.png", "a3.png", "a4.png", "a5.png"]);
    let mut app = TlStackApp::new_for_test();
    app.load_input_dir(dir.clone());
    app.cfg.develop.enabled = true;
    app.cfg.keyframes.set(Keyframe { frame: "a1.png".into(), exposure: 0.0, ..Default::default() });
    app.cfg.keyframes.set(Keyframe { frame: "a5.png".into(), exposure: 3.0, ..Default::default() });
    // a2 is excluded: the export sees a1, a3, a4, a5, so a3 sits one third along the ramp.
    app.frame_enabled[1] = false;
    app.current_frame_idx = 0;
    app.select_frame(2);
    let run_frames = app.enabled_frames();
    let want = app
        .cfg
        .keyframes
        .resolve(&run_frames)
        .develop_for(&app.cfg.develop, 1)
        .exposure;
    assert!((app.cfg.develop.exposure - want).abs() < 1e-6);
    assert!((want - 1.5).abs() > 0.2, "must differ from the all-frames position ({want})");
    assert_eq!(app.keyframe_frame_indices(), vec![0, 4], "markers sit on the original frames");

    // Reset all neither adds a keyframe nor changes the keyed value of this frame.
    app.cfg.develop.contrast = 40.0;
    app.reset_develop();
    assert_eq!(app.cfg.keyframes.keyframes.len(), 2);
    assert_eq!(app.cfg.develop.contrast, 0.0);
    assert!((app.cfg.develop.exposure - want).abs() < 1e-6);

    // An unreadable sidecar in a newly opened folder does not inherit these keyframes.
    let broken = temp_frames_dir("kf_broken", &["b1.png", "b2.png"]);
    std::fs::write(sidecar_path_for_dir(&broken), b"<tlstack><develop").unwrap();
    app.load_input_dir(broken.clone());
    assert!(app.cfg.keyframes.keyframes.is_empty());
    assert_eq!(std::fs::read(sidecar_path_for_dir(&broken)).unwrap(), b"<tlstack><develop");
}

/// Radial, brush and foreground layers placed off-centre, so a wrong orientation shows.
fn off_centre_layers(app: &mut TlStackApp, w: u32, h: u32) {
    let mut brush = BrushMask::for_frame(w, h);
    brush.stroke((0.1, 0.85), (0.35, 0.6), 0.06, 0.9, false);
    app.cfg.masks.add(MaskShape::Radial(RadialMask {
        cx: 0.8,
        cy: 0.25,
        rx: 0.3,
        ry: 0.12,
        angle_deg: 30.0,
    }));
    app.cfg.masks.add(MaskShape::Brush(brush));
    app.cfg.masks.add(MaskShape::Foreground);
    app.cfg.masks.layers[0].adjust.exposure = 1.0;
    app.cfg.masks.layers[1].adjust.temperature = 50.0;
    app.cfg.masks.layers[1].adjust.saturation = 40.0;
    app.cfg.masks.layers[2].adjust.exposure = -1.0;
    app.cfg.masks.layers[2].feather = 8.0;
}

#[test]
fn mask_layers_show_in_the_preview_exactly_where_the_export_puts_them() {
    let mut app = TlStackApp::new_for_test();
    app.preview_exposure = 0.0;
    let img = starry_image();
    app.stacked_preview_gen = 1;
    let plain = app.build_stacked_preview_rgb(&img, 4096, None);

    // Layers alone, global adjustments off and neutral: still applied.
    off_centre_layers(&mut app, img.width, img.height);
    let mut sky = SkyMask::empty(img.width, img.height);
    sky.alpha[..(img.width * 90) as usize].fill(1.0);
    app.sky_mask = Some(sky.clone());
    app.mask_tex_dirty = true;
    assert!(!app.cfg.develop.is_active());
    let shown = app.build_stacked_preview_rgb(&img, 4096, None);
    assert!(shown.2 != plain.2, "layers must show without any global adjustment");
    assert!(app.layer_planes.is_some());

    // The export stage: sensor orientation, planes built for the frame.
    let mut export = img.clone();
    tlstack_core::apply_masks(&mut export, &app.cfg.masks, Some(&sky));
    assert!(shown.2 == export.to_srgb_u8_preview(4096, 0.0).2);
    // The run is handed the same layers.
    assert_eq!(app.build_effective_config().masks, app.cfg.masks);

    // Turned and mirrored previews show each layer where the export puts it.
    let close = |a: &[u8], b: &[u8]| a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.abs_diff(*y) <= 1);
    for step in 0..4 {
        app.cfg.orientation.rotate_cw();
        if step == 2 {
            app.cfg.orientation.toggle_flip_h();
        }
        let want = app.cfg.orientation.apply_to_image(&export).to_srgb_u8_preview(4096, 0.0);
        let turned = app.build_stacked_preview_rgb(&img, 4096, None);
        assert_eq!((turned.0, turned.1), (want.0, want.1));
        assert!(close(&turned.2, &want.2), "preview and export disagree in {}", app.cfg.orientation.summary());
        // The current-frame pane and the full-resolution Refresh agree as well.
        let current = app.build_preview_rgb(StageId::DecodedProxy, 1, &img, 4096, None);
        assert!(close(&current.2, &want.2));
        app.preview_full_res = true;
        assert!(close(&app.build_stacked_preview_rgb(&img, 4096, None).2, &want.2));
        assert!(close(&app.build_preview_rgb(StageId::DecodedProxy, 1, &img, 4096, None).2, &want.2));
        app.preview_full_res = false;
    }
    app.cfg.orientation = Orientation::IDENTITY;

    // Repainting the sky mask moves the Foreground layer (its planes are rebuilt).
    let before_paint = app.build_stacked_preview_rgb(&img, 4096, None);
    if let Some(m) = &mut app.sky_mask {
        m.alpha.fill(1.0);
    }
    app.mask_tex_dirty = true;
    let after_paint = app.build_stacked_preview_rgb(&img, 4096, None);
    assert!(after_paint.2 != before_paint.2, "the foreground layer must follow the sky mask");
    // All Sky ignores the painted mask: same result as a mask that is sky everywhere.
    if let Some(m) = &mut app.sky_mask {
        m.alpha.fill(0.0);
    }
    app.mask_tex_dirty = true;
    app.cfg.stack.ground_mode = GroundMode::AllSky;
    assert!(app.build_stacked_preview_rgb(&img, 4096, None).2 == after_paint.2);

    // Master switch off: the undeveloped preview again, layers kept.
    app.cfg.masks.enabled = false;
    assert!(app.build_stacked_preview_rgb(&img, 4096, None).2 == plain.2);
    assert_eq!(app.cfg.masks.layers.len(), 3);
}

#[test]
fn layer_slider_and_brush_edits_redraw_the_proxy_quickly() {
    let mut app = TlStackApp::new_for_test();
    app.compute.proxy_max_dim = 1600;
    let img = proxy_sized_image();
    off_centre_layers(&mut app, img.width, img.height);
    app.cfg.develop.enabled = true;
    app.cfg.develop.contrast = 20.0;
    let _ = app.build_preview_rgb(StageId::DecodedProxy, 1, &img, 4096, None);
    let planes_before = app.layer_planes.as_ref().map(|(k, _)| *k);

    // Adjusting a layer reuses the planes: only the per-pixel pass runs.
    let mut best = f64::MAX;
    for step in 0..10 {
        app.cfg.masks.layers[0].adjust.exposure = 0.1 * step as f32;
        app.cfg.masks.layers[1].opacity = 0.5 + 0.04 * step as f32;
        let t = std::time::Instant::now();
        let _ = app.build_preview_rgb(StageId::DecodedProxy, 1, &img, 4096, None);
        best = best.min(t.elapsed().as_secs_f64() * 1000.0);
    }
    assert_eq!(app.layer_planes.as_ref().map(|(k, _)| *k), planes_before, "sliders must not rebuild planes");
    eprintln!("layer slider redraw (1600 px, develop + 3 layers): best {best:.1} ms");

    // A brush stroke changes the geometry: planes are rebuilt, still interactive.
    let mut best_paint = f64::MAX;
    for step in 0..6 {
        if let MaskShape::Brush(b) = &mut app.cfg.masks.layers[1].shape {
            b.stamp(0.3 + 0.05 * step as f32, 0.4, 0.05, 0.6, false);
        }
        let t = std::time::Instant::now();
        let _ = app.build_preview_rgb(StageId::DecodedProxy, 1, &img, 4096, None);
        best_paint = best_paint.min(t.elapsed().as_secs_f64() * 1000.0);
    }
    assert_ne!(app.layer_planes.as_ref().map(|(k, _)| *k), planes_before);
    eprintln!("layer brush redraw (1600 px, planes rebuilt): best {best_paint:.1} ms");
    if timing_budgets_enforced() {
        assert!(best < 40.0, "layer slider redraw took {best:.1} ms");
        assert!(best_paint < 120.0, "brush redraw took {best_paint:.1} ms");
    }
}

#[test]
fn the_crop_belongs_to_the_sequence() {
    let dir = temp_frames_dir("crop_sidecar", &["a1.png", "a2.png"]);
    let crop = Crop { rect: Some(CropRect { x: 0.1, y: 0.2, w: 0.5, h: 0.4 }), ratio: CropRatio::Fixed(16, 9) };
    let mut app = TlStackApp::new_for_test();
    app.load_input_dir(dir.clone());
    app.cfg.crop = crop;
    assert!(app.sidecar_is_unsaved());
    assert_eq!(app.build_effective_config_for_output(None).crop, crop);
    assert_eq!(app.to_stack_preset().to_stack_config(None).crop, Crop::default(), "not in presets");
    app.apply_stack_preset(&StackPreset::builtin_presets()[0]);
    app.reset_develop();
    app.cfg.develop.enabled = false;
    assert_eq!(app.cfg.crop, crop);
    app.save_sidecar();
    assert!(!app.sidecar_is_unsaved());

    let mut fresh = TlStackApp::new_for_test();
    fresh.load_input_dir(dir.clone());
    assert_eq!(fresh.cfg.crop, crop);
    // A queued folder uses its own crop, never the one of the open sequence.
    let plain = temp_frames_dir("crop_plain", &["b1.png", "b2.png"]);
    fresh.cfg.crop.ratio = CropRatio::Free;
    // The same goes for the measured sky of Stretch.
    (fresh.cfg.develop.stretch, fresh.cfg.develop.sky_level) = (40.0, 0.02);
    fresh.add_folders_to_queue(vec![dir.clone(), plain.clone()]);
    let queued = &fresh.batch_queue[1].cfg.develop;
    assert_eq!((queued.stretch, queued.sky_level), (40.0, 0.0));
    assert_eq!(fresh.batch_queue[0].cfg.crop, crop);
    assert_eq!(fresh.batch_queue[1].cfg.crop, Crop::default());

    fresh.load_input_dir(plain);
    assert_eq!(fresh.cfg.crop, Crop::default());
    let broken = temp_frames_dir("crop_broken", &["c1.png"]);
    std::fs::write(sidecar_path_for_dir(&broken), b"<tlstack><crop").unwrap();
    app.load_input_dir(broken);
    assert_eq!(app.cfg.crop, Crop::default());
}

#[test]
fn mask_layers_live_in_the_sidecar_and_never_in_presets() {
    let dir = temp_frames_dir("layers_sidecar", &["a1.png", "a2.png"]);
    let mut app = TlStackApp::new_for_test();
    app.load_input_dir(dir.clone());
    off_centre_layers(&mut app, 300, 200);
    app.cfg.masks.layers[0].name = "Zodiacal glow layer".into();
    assert!(app.sidecar_is_unsaved());
    app.save_sidecar();
    assert!(!app.sidecar_is_unsaved());
    let source = std::fs::read(dir.join("a1.png")).unwrap();
    assert_eq!(source, b"x", "frames are never written");

    // A stacking preset or a reset keeps the layers; presets do not store them.
    let layers = app.cfg.masks.clone();
    app.apply_stack_preset(&StackPreset::builtin_presets()[0]);
    assert_eq!(app.cfg.masks, layers);
    assert!(!app.preset_is_modified());
    let stored = serde_json::to_string(&app.to_stack_preset()).unwrap();
    assert!(!stored.contains("Zodiacal glow layer"), "layers must not leak into presets");

    // Opening the folder in a fresh session brings every layer back, brush included.
    let mut fresh = TlStackApp::new_for_test();
    fresh.cfg.masks.add(MaskShape::Sky);
    fresh.selected_layer = Some(0);
    fresh.load_input_dir(dir.clone());
    assert_eq!(fresh.cfg.masks, layers);
    assert!(fresh.selected_layer.is_none() && fresh.layer_undo.is_empty());
    // Queueing the folder from another session uses its own layers.
    let mut other = TlStackApp::new_for_test();
    other.add_folders_to_queue(vec![dir.clone()]);
    assert_eq!(other.batch_queue[0].cfg.masks, layers);

    // Another folder starts without this sequence's layers; a broken sidecar too.
    let plain = temp_frames_dir("layers_plain", &["b1.png"]);
    fresh.load_input_dir(plain);
    assert!(fresh.cfg.masks.layers.is_empty());
    app.load_input_dir(dir.clone());
    let broken = temp_frames_dir("layers_broken", &["c1.png"]);
    std::fs::write(sidecar_path_for_dir(&broken), b"<tlstack><masks").unwrap();
    app.load_input_dir(broken);
    assert!(app.cfg.masks.layers.is_empty());
}

#[test]
fn brush_strokes_undo_and_redo_without_touching_other_layers() {
    let mut app = TlStackApp::new_for_test();
    app.add_layer(LayerKind::Radial);
    app.add_layer(LayerKind::Brush);
    let empty = app.cfg.masks.clone();
    let paint = |app: &mut TlStackApp, x: f32| {
        app.push_layers_undo();
        if let MaskShape::Brush(b) = &mut app.cfg.masks.layers[1].shape {
            b.stroke((x, 0.2), (x, 0.8), 0.05, 1.0, false);
        }
    };
    paint(&mut app, 0.3);
    let one = app.cfg.masks.clone();
    paint(&mut app, 0.7);
    let two = app.cfg.masks.clone();
    assert!(one != empty && two != one);
    app.undo_layers();
    assert_eq!(app.cfg.masks, one);
    app.undo_layers();
    assert_eq!(app.cfg.masks, empty);
    app.redo_layers();
    app.redo_layers();
    assert_eq!(app.cfg.masks, two);
    // A new stroke after an undo drops the redo branch.
    app.undo_layers();
    paint(&mut app, 0.5);
    assert!(app.layer_redo.is_empty());
    app.redo_layers();
    assert!(app.cfg.masks != two && app.cfg.masks != one);
}

#[test]
fn star_shape_setting_reaches_the_preset_and_the_saved_state() {
    let mut app = TlStackApp::new_for_test();
    app.cfg.astro.star_shape_enabled = true;
    app.cfg.astro.star_shape_strength = 0.6;
    assert!(app.preset_is_modified());
    let json = serde_json::to_string(&app.to_persisted_state()).unwrap();
    let saved: PersistedGuiState = serde_json::from_str(&json).unwrap();
    let mut restored = TlStackApp::new_for_test();
    restored.restore_persisted(saved);
    assert_eq!(restored.cfg.astro, app.cfg.astro);
    assert_eq!(restored.build_effective_config().astro, app.cfg.astro);
}

/// A finished preview whose stack is `plain` everywhere and `corrected` after the correction.
fn send_star_preview(app: &mut TlStackApp, plain: u16, corrected: Option<u16>, skipped: Option<&str>) {
    let result = PreviewResult {
        meteors: None,
        scan_mask: None,
        reference_image: flat_image(plain),
        stacked_image: flat_image(plain),
        reference_stars: Vec::new(),
        avg_inliers: 0,
        avg_rms_px: 0.0,
        alignment_failures: 0,
        elapsed_secs: 0.0,
        passthrough: false,
        compute_backend_used: "CPU".to_string(),
        gpu_fallback_warning: None,
        star_color_refs: None,
        corrected_image: corrected.map(flat_image),
        star_correction: (corrected.is_some() || skipped.is_some()).then(|| StarCorrectionReport {
            corrected_median: 0,
            skipped: skipped.map(Into::into),
        }),
    };
    app.tx.send(WorkerMsg::PreviewDone { session_id: app.session_id, index: app.current_frame_idx, input_color: InputColorSpace::Srgb, result: Ok(result) }).unwrap();
    app.poll_messages(&egui::Context::default());
}

#[test]
fn star_shape_strength_mixes_without_a_new_preview() {
    let mut app = TlStackApp::new_for_test();
    app.preview_exposure = 0.0;
    app.cfg.astro.star_shape_enabled = true;
    app.cfg.astro.star_shape_strength = 1.0;
    send_star_preview(&mut app, 1000, Some(9000), None);
    let shown = |strength: f32, app: &mut TlStackApp| {
        app.cfg.astro.star_shape_strength = strength;
        app.stacked_oriented_proxy().unwrap().data[0]
    };
    assert_eq!(shown(1.0, &mut app), 9000);
    assert_eq!(shown(0.5, &mut app), 5000);
    assert_eq!(shown(0.25, &mut app), 3000);
    assert_eq!(shown(0.0, &mut app), 1000);
    assert!(!app.is_previewing);

    // Turned pictures, the picture on screen and the full-size Refresh mix the same way.
    app.cfg.astro.star_shape_strength = 0.5;
    app.cfg.orientation.rotate_cw();
    let turned = app.stacked_oriented_proxy().unwrap();
    assert_eq!((turned.width, turned.height, turned.data[0]), (4, 8, 5000));
    let source = app.stacked_preview.clone().unwrap();
    let want = turned.to_srgb_u8_preview(4096, 0.0).2;
    assert!(app.build_stacked_preview_rgb(&source, 4096, None).2 == want);
    app.preview_full_res = true;
    assert!(app.build_stacked_preview_rgb(&source, 4096, None).2 == want);

    // Off, or left to BlurXTerminator: the plain stack.
    app.preview_full_res = false;
    app.rc_astro_on = true;
    app.cfg.rc_astro.bxt_enabled = true;
    assert_eq!(app.stacked_oriented_proxy().unwrap().data[0], 1000);
    app.cfg.rc_astro.bxt_enabled = false;
    app.cfg.astro.star_shape_enabled = false;
    assert_eq!(app.stacked_oriented_proxy().unwrap().data[0], 1000);
}

#[test]
fn switching_star_shape_on_asks_for_a_new_preview() {
    let mut app = TlStackApp::new_for_test();
    app.cfg.astro.star_shape_enabled = true;
    assert!(!app.star_shape_preview_outdated(), "there is no preview yet");
    app.cfg.astro.star_shape_enabled = false;
    send_star_preview(&mut app, 10, None, None);
    assert!(!app.star_shape_preview_outdated());
    app.cfg.astro.star_shape_enabled = true;
    assert!(app.star_shape_preview_outdated());
    send_star_preview(&mut app, 10, Some(20), None);
    app.cfg.astro.star_shape_strength = 0.4;
    assert!(!app.star_shape_preview_outdated(), "strength needs no new preview");
    // A preview that says why nothing was done is up to date too.
    send_star_preview(&mut app, 10, None, Some("too few stars to learn the lens smear"));
    assert!(!app.star_shape_preview_outdated());
    // BlurXTerminator does the work, so there is nothing to ask for.
    app.rc_astro_on = true;
    app.cfg.rc_astro.bxt_enabled = true;
    app.preview_rc_astro_pending = app.rc_astro_in_use();
    send_star_preview(&mut app, 10, None, Some("BlurXTerminator already corrects star shapes"));
    assert!(!app.star_shape_preview_outdated());
    // Without it that preview is out of date: the star shape correction would work now.
    app.cfg.rc_astro.bxt_enabled = false;
    assert!(app.star_shape_preview_outdated());
}

#[test]
fn switching_blurxterminator_redraws_the_stacked_preview() {
    let mut app = TlStackApp::new_for_test();
    app.cfg.astro.star_shape_enabled = true;
    app.cfg.rc_astro.bxt_enabled = true;
    send_star_preview(&mut app, 1000, Some(9000), None);
    app.redraw_when_star_shape_switches();
    app.pending_preview_since = None;
    app.redraw_when_star_shape_switches();
    assert!(app.pending_preview_since.is_none(), "nothing changed");
    // In the settings window or in the sidebar.
    app.rc_astro_on = true;
    app.redraw_when_star_shape_switches();
    assert!(app.pending_preview_since.take().is_some(), "the plain stack must be shown");
    app.cfg.rc_astro.bxt_enabled = false;
    app.redraw_when_star_shape_switches();
    assert!(app.pending_preview_since.take().is_some(), "the corrected stack must be shown");
}

#[test]
fn a_run_says_why_star_shapes_were_not_corrected() {
    let mut app = single_image_app(24);
    let report = StarCorrectionReport { corrected_median: 0, skipped: Some("too few stars to learn the lens smear".into()) };
    app.is_batch_running = true;
    let done = WorkerMsg::BatchDone { output_dir: PathBuf::from("out"), result: Box::new(Ok(run_report(24, 24, 0, false, Some(report)))) };
    app.tx.send(done).unwrap();
    app.poll_messages(&egui::Context::default());
    let toast = app.toasts.visible().iter().find(|t| t.text.contains("too few stars to learn")).expect("a message");
    assert!(toast.kind == ToastKind::Warning);
}

#[test]
fn state_saved_before_the_develop_stage_still_loads() {
    let mut json: serde_json::Value = serde_json::to_value(TlStackApp::new_for_test().to_persisted_state()).unwrap();
    let preset = json.get_mut("preset").unwrap().as_object_mut().unwrap();
    assert!(preset.remove("develop").is_some());
    assert!(preset.remove("exif_compensation").is_some());
    let saved: PersistedGuiState = serde_json::from_value(json).unwrap();
    let mut app = TlStackApp::new_for_test();
    app.restore_persisted(saved);
    assert_eq!(app.cfg.develop, DevelopConfig::default());
    assert!(!app.cfg.keyframes.exif_compensation);
}

#[test]
fn new_settings_survive_the_preset_and_persisted_state_round_trip() {
    let mut app = TlStackApp::new_for_test();
    app.cfg.flicker.enabled = true;
    app.cfg.flicker.strength = 0.6;
    app.cfg.passthrough.mode = PassthroughMode::UnalignedBlend;
    app.cfg.passthrough.min_stars = 20;
    app.cfg.astro.color_calibration_enabled = true;
    app.cfg.astro.star_saturation = 2.2;
    app.optics_override.focal_length_mm = Some(14.0);
    app.output_mode = OutputMode::SingleImage;
    app.single_image_filename = "milky_way".into();

    let json = serde_json::to_string(&app.to_persisted_state()).unwrap();
    let saved: PersistedGuiState = serde_json::from_str(&json).unwrap();
    assert_eq!(saved.optics_override.focal_length_mm, Some(14.0));

    let mut restored = TlStackApp::new_for_test();
    restored.apply_stack_preset(&saved.preset);
    assert_eq!(restored.output_mode, OutputMode::SingleImage);
    assert_eq!(restored.single_image_filename, "milky_way");
    assert_eq!(restored.cfg.flicker, app.cfg.flicker);
    assert_eq!(restored.cfg.passthrough, app.cfg.passthrough);
    assert_eq!(restored.cfg.astro, app.cfg.astro);
    assert_eq!(restored.build_effective_config().astro, app.cfg.astro);
    assert!(!restored.preset_is_modified());
    restored.cfg.astro.star_reduction_enabled = true;
    assert!(restored.preset_is_modified());
}

#[test]
fn folders_added_to_queue_keep_compute_settings() {
    let dir = temp_frames_dir("queue_compute", &["a1.png", "a2.png"]);
    let mut app = TlStackApp::new_for_test();
    app.compute.profile = PerformanceProfile::Eco;
    app.compute.manual_threads = Some(2);
    app.add_folders_to_queue(vec![dir]);
    assert_eq!(app.batch_queue.len(), 1);
    assert_eq!(app.batch_queue[0].cfg.compute, app.compute);
}

#[test]
fn preset_unmodified_after_apply() {
    let mut app = TlStackApp::new_for_test();
    let p = StackPreset::builtin_presets()[1].clone();
    app.apply_stack_preset(&p);
    assert!(!app.preset_is_modified());
}

#[test]
fn preset_modified_after_change() {
    let mut app = TlStackApp::new_for_test();
    app.apply_stack_preset(&StackPreset::builtin_presets()[0]);
    app.cfg.window_size += 1;
    assert!(app.preset_is_modified());
}

fn temp_frames_dir(tag: &str, names: &[&str]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tlstack_gui_test_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for n in names {
        std::fs::write(dir.join(n), b"x").unwrap();
    }
    dir
}

#[test]
fn modified_mark_survives_restart_without_stored_baseline() {
    // State saved by the previous version: a builtin preset name with edited settings.
    let mut src = TlStackApp::new_for_test();
    src.apply_stack_preset(&StackPreset::builtin_presets()[0]);
    src.cfg.window_size += 2;
    let mut saved = src.to_persisted_state();
    saved.baseline_preset = None;
    let mut app = TlStackApp::new_for_test();
    app.restore_persisted(saved);
    assert!(app.preset_is_modified());
}

#[test]
fn modified_mark_survives_restart_with_stored_baseline() {
    let mut src = TlStackApp::new_for_test();
    src.kappa = 3.7;
    let mut app = TlStackApp::new_for_test();
    app.restore_persisted(src.to_persisted_state());
    assert!(app.preset_is_modified());
}

#[test]
fn saving_preset_renames_it_after_the_file() {
    let dir = temp_frames_dir("save_preset", &[]);
    let mut app = TlStackApp::new_for_test();
    app.kappa = 3.7;
    let path = dir.join("my_night.toml");
    app.save_preset_to(&path);
    assert_eq!(app.selected_preset_name, "my_night");
    assert!(!app.preset_is_modified());
    assert_eq!(StackPreset::load_from_file(&path).unwrap().name, "my_night");
}

#[test]
fn load_is_ignored_while_batch_runs() {
    let dir = temp_frames_dir("busy", &["a1.png", "a2.png"]);
    let mut app = TlStackApp::new_for_test();
    app.is_batch_running = true;
    app.load_input_dir(dir);
    assert!(app.input_dir.is_none());
}

#[test]
fn rescan_keeps_mask_and_exclusions() {
    let dir = temp_frames_dir("rescan", &["a1.png", "a2.png", "a3.png"]);
    let mut app = TlStackApp::new_for_test();
    app.load_input_dir(dir.clone());
    app.frame_enabled[1] = false; // a2
    let mut m = SkyMask::full_sky(8, 8);
    m.alpha.fill(0.25);
    app.sky_mask = Some(m);
    app.mask_untouched = false;
    std::fs::write(dir.join("a0.png"), b"x").unwrap();
    app.load_input_dir(dir.clone());
    assert_eq!(app.input_frames.len(), 4);
    let a2 = app.input_frames.iter().position(|p| p.ends_with("a2.png")).unwrap();
    assert_eq!(app.frame_enabled.iter().filter(|e| !**e).count(), 1);
    assert!(!app.frame_enabled[a2]);
    assert_eq!(app.sky_mask.as_ref().map(|m| m.alpha[0]), Some(0.25));
    assert!(!app.mask_untouched);
}

#[test]
fn a_late_preview_does_not_replace_the_frame_chosen_meanwhile() {
    let dir = std::env::temp_dir().join(format!("tlstack_late_preview_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..5u16 {
        let mut img = tlstack_core::image_buf::LinearImage::new_zeroed(64, 48);
        img.data.fill(1000 * (i + 1));
        let path = dir.join(format!("f{i}.tif"));
        tlstack_core::io::save_image(&img, &path, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
    }
    // The frame on screen when the preview ends: another one, or the same one again.
    for (last, shown) in [(4, false), (2, true)] {
        let mut app = TlStackApp::new_for_test();
        TlStackApp::spawn_frame_loader_worker(Arc::clone(&app.frame_loader_slot), app.tx.clone());
        app.cfg.input_color = tlstack_core::io::InputColorSpace::Linear;
        app.load_input_dir(dir.clone());
        assert_eq!(app.current_frame_idx, 2);
        app.request_preview_stack();
        assert!(app.is_previewing);
        app.select_frame(4);
        app.select_frame(last);
        let start = std::time::Instant::now();
        while app.is_previewing || app.is_loading_frame {
            assert!(start.elapsed().as_secs() < 60, "the preview did not end");
            app.poll_messages(&egui::Context::default());
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let texts: Vec<&str> = app.toasts.visible().iter().map(|t| t.text.as_str()).collect();
        assert!(!texts.iter().any(|t| t.contains("error")), "{texts:?}");
        assert_eq!(app.current_image.as_ref().unwrap().data[0], 1000 * (last as u16 + 1), "frame on screen");
        assert_eq!(app.stacked_preview.is_some(), shown, "going to {last}");
        assert_eq!(app.view_mode == PreviewViewMode::Split, shown);
        assert_eq!(texts.iter().any(|t| t.contains("Preview of frame 3 ")), !shown, "{texts:?}");
        app.frame_loader_slot.0.lock().unwrap().shutdown = true;
        app.frame_loader_slot.1.notify_one();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_preview_error_is_shown_on_another_frame_too() {
    let mut app = TlStackApp::new_for_test();
    app.is_previewing = true;
    app.current_frame_idx = 4;
    let failed = WorkerMsg::PreviewDone { session_id: app.session_id, index: 2, input_color: InputColorSpace::Srgb, result: Err("no stars".into()) };
    app.tx.send(failed).unwrap();
    app.poll_messages(&egui::Context::default());
    assert!(!app.is_previewing);
    let toast = app.toasts.visible().iter().find(|t| t.text == "Preview error: no stars").expect("error toast");
    assert!(toast.kind == crate::ui::toast::ToastKind::Error);
}

#[test]
fn preview_done_reports_unaligned_frames() {
    let mut app = TlStackApp::new_for_test();
    app.is_previewing = true;
    let img = || tlstack_core::image_buf::LinearImage::new_zeroed(2, 2);
    app.tx
        .send(WorkerMsg::PreviewDone {
            session_id: app.session_id,
            index: 0,
            input_color: InputColorSpace::Srgb,
            result: Ok(tlstack_core::pipeline::PreviewResult {
                meteors: None,
                scan_mask: None,
                reference_image: img(),
                stacked_image: img(),
                reference_stars: Vec::new(),
                avg_inliers: 40,
                avg_rms_px: 0.5,
                alignment_failures: 3,
                elapsed_secs: 1.0,
                passthrough: false,
                compute_backend_used: "CPU".to_string(),
                gpu_fallback_warning: None,
                star_color_refs: None,
                corrected_image: None,
                star_correction: None,
            }),
        })
        .unwrap();
    app.poll_messages(&egui::Context::default());
    let t = app.toasts.visible().iter().find(|t| t.text.contains("skipped 3")).expect("preview toast");
    assert!(t.kind == crate::ui::toast::ToastKind::Warning);
}

#[test]
fn preset_unmodified_after_reset() {
    let mut app = TlStackApp::new_for_test();
    app.kappa = 3.3;
    app.reset_settings_to_defaults();
    assert!(!app.preset_is_modified());
}

#[test]
fn preset_apply_and_reset_preserve_orientation_and_watermark() {
    let mut app = TlStackApp::new_for_test();
    app.apply_stack_preset(&StackPreset::builtin_presets()[0]);
    app.cfg.orientation.rotate_cw();
    app.cfg.watermark.enabled = true;
    app.cfg.watermark.image_path = Some(PathBuf::from("my_logo.png"));
    app.cfg.watermark.scale_pct = 18.0;

    // Rotating or enabling watermark must NOT mark the stacking preset as modified.
    assert!(!app.preset_is_modified());

    // Applying another built-in preset preserves both orientation and watermark.
    app.apply_stack_preset(&StackPreset::builtin_presets()[1]);
    assert_eq!(app.cfg.orientation.rotation_quarter_turns, 1);
    assert!(app.cfg.watermark.enabled);
    assert_eq!(app.cfg.watermark.scale_pct, 18.0);
    assert!(!app.preset_is_modified());

    // Resetting settings to defaults also preserves orientation and watermark.
    app.reset_settings_to_defaults();
    assert_eq!(app.cfg.orientation.rotation_quarter_turns, 1);
    assert!(app.cfg.watermark.enabled);
    assert_eq!(app.cfg.watermark.image_path, Some(PathBuf::from("my_logo.png")));

    // Persisted state keeps them across restarts.
    let saved = app.to_persisted_state();
    let mut restored = TlStackApp::new_for_test();
    restored.restore_persisted(saved);
    assert_eq!(restored.cfg.orientation.rotation_quarter_turns, 1);
    assert!(restored.cfg.watermark.enabled);
    assert_eq!(restored.cfg.watermark.image_path, Some(PathBuf::from("my_logo.png")));
}

#[test]
fn loaded_toml_applies_orientation_and_watermark_only_when_present() {
    let dir = temp_frames_dir("preset_orient_wm", &[]);
    let mut app = TlStackApp::new_for_test();
    app.cfg.orientation.rotate_cw();
    app.cfg.watermark.enabled = true;
    app.cfg.watermark.scale_pct = 22.0;

    // 1. Legacy TOML without orientation/watermark keeps current values
    let legacy_path = dir.join("legacy.toml");
    std::fs::write(&legacy_path, "name = \"Legacy\"\nwindow_size = 7\n").unwrap();
    let loaded_legacy = StackPreset::load_from_file_detailed(&legacy_path).unwrap();
    assert!(!loaded_legacy.has_orientation);
    assert!(!loaded_legacy.has_watermark);
    app.apply_loaded_preset_file(&loaded_legacy);
    assert_eq!(app.cfg.window_size, 7);
    assert_eq!(app.cfg.orientation.rotation_quarter_turns, 1);
    assert!(app.cfg.watermark.enabled);

    // 2. Full TOML with orientation & watermark applies them
    let mut full = StackPreset::default();
    full.orientation.toggle_flip_h();
    full.watermark.enabled = true;
    full.watermark.scale_pct = 9.0;
    let full_path = dir.join("full.toml");
    full.save_to_file(&full_path).unwrap();
    let loaded_full = StackPreset::load_from_file_detailed(&full_path).unwrap();
    assert!(loaded_full.has_orientation);
    assert!(loaded_full.has_watermark);
    app.apply_loaded_preset_file(&loaded_full);
    assert!(app.cfg.orientation.flip_h);
    assert_eq!(app.cfg.orientation.rotation_quarter_turns, 0);
    assert_eq!(app.cfg.watermark.scale_pct, 9.0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn refresh_renders_full_res_without_polluting_stage_cache_and_auto_returns_to_proxy() {
    let mut app = TlStackApp::new_for_test();
    // Simulate a 24 MP-like large frame (3000x2000 > proxy_max_dim 1400)
    let img = LinearImage::new_zeroed(3000, 2000);
    let tag = hash_stage_key(&(1u64, 0usize));

    // 1. Explicit Refresh: renders at full resolution (clamped to max_tex_side=8192)
    // and MUST NOT insert anything into StageCache.
    app.refresh_preview_now();
    let (w_full, h_full, _) = app.build_preview_rgb(StageId::DecodedProxy, tag, &img, 8192, None);
    assert_eq!((w_full, h_full), (3000, 2000));
    assert_eq!(app.stage_cache.stats().entries, 0);

    // Respects GPU max_texture_side cap when smaller than image
    let (w_cap, h_cap, _) = app.build_preview_rgb(StageId::DecodedProxy, tag, &img, 2048, None);
    assert_eq!(w_cap, 2048);
    assert!(h_cap <= 2048);
    assert_eq!(app.stage_cache.stats().entries, 0);

    // 2. Subsequent Auto update returns to proxy resolution and populates StageCache
    app.schedule_preview_refresh();
    let (w_proxy, h_proxy, _) = app.build_preview_rgb(StageId::DecodedProxy, tag, &img, 8192, None);
    assert_eq!(w_proxy, app.compute.effective_proxy_max_dim());
    assert!(h_proxy < 2000);
    assert!(app.stage_cache.stats().entries > 0);
}

#[test]
fn gui_proxy_pipeline_reuses_stage_cache_on_watermark_and_orientation_changes() {
    let mut app = TlStackApp::new_for_test();
    let img = LinearImage::new_zeroed(2400, 1600);
    let tag = hash_stage_key(&(1u64, 0usize));
    let wm = LoadedWatermark::from_rgba8(16, 8, [255, 255, 255, 255].repeat(16 * 8));

    // First proxy render populates DecodedProxy + OrientedProxy
    let _ = app.build_preview_rgb(StageId::DecodedProxy, tag, &img, 8192, None);
    let hits_after_first = app.stage_cache.stats().hits;

    // Watermark/exposure change hits OrientedProxy directly without recomputing upstream
    app.cfg.watermark.enabled = true;
    app.cfg.watermark.image_path = Some(PathBuf::from("wm.png"));
    let _ = app.build_preview_rgb(StageId::DecodedProxy, tag, &img, 8192, Some(&wm));
    assert!(app.stage_cache.stats().hits > hits_after_first);

    // Orientation change hits DecodedProxy (upstream downsample reused)
    let hits_before_rot = app.stage_cache.stats().hits;
    app.cfg.orientation.rotate_cw();
    let (rw, rh, _) = app.build_preview_rgb(StageId::DecodedProxy, tag, &img, 8192, Some(&wm));
    assert!(rh > rw, "90° CW rotation must swap proxy dimensions");
    assert!(app.stage_cache.stats().hits > hits_before_rot);
}

#[test]
fn gpu_fallback_emits_warning_toast_in_preview_refresh_and_batch() {
    let mut app = TlStackApp::new_for_test();
    app.compute.compute_mode = ComputeMode::Gpu;
    app.cfg.develop.enabled = true;
    app.cfg.develop.exposure = 0.5;
    let img = LinearImage::new_zeroed(64, 48);
    let tag = hash_stage_key(&(7u64, 0usize));

    // 1. Forced GPU failure during full-resolution Refresh falls back to CPU & shows Warning Toast.
    app.refresh_preview_now();
    let (w, h, _) = tlstack_core::with_forced_gpu_failure_for_test(|| {
        app.build_preview_rgb(StageId::DecodedProxy, tag, &img, 4096, None)
    });
    assert_eq!((w, h), (64, 48));
    let refresh_toast = app
        .toasts
        .visible()
        .iter()
        .find(|t| t.text.contains("GPU unavailable — running on CPU"))
        .expect("expected GPU fallback warning toast on Refresh");
    assert!(refresh_toast.kind == ToastKind::Warning);

    // 2. PreviewDone carrying a GPU fallback warning surfaces it as a Warning Toast.
    let mut app2 = TlStackApp::new_for_test();
    app2.is_previewing = true;
    let tiny = || LinearImage::new_zeroed(4, 4);
    app2.tx
        .send(WorkerMsg::PreviewDone {
            session_id: app2.session_id,
            index: 0,
            input_color: InputColorSpace::Srgb,
            result: Ok(PreviewResult {
                meteors: None,
                scan_mask: None,
                reference_image: tiny(),
                stacked_image: tiny(),
                reference_stars: Vec::new(),
                avg_inliers: 25,
                avg_rms_px: 0.3,
                alignment_failures: 0,
                elapsed_secs: 0.2,
                passthrough: false,
                compute_backend_used: "CPU (fallback)".to_string(),
                gpu_fallback_warning: Some("GPU unavailable — running on CPU (test)".into()),
                star_color_refs: None,
                corrected_image: None,
                star_correction: None,
            }),
        })
        .unwrap();
    app2.poll_messages(&egui::Context::default());
    let prev_toast = app2
        .toasts
        .visible()
        .iter()
        .find(|t| t.text.contains("GPU unavailable — running on CPU"))
        .expect("expected GPU fallback warning toast on PreviewDone");
    assert!(prev_toast.kind == ToastKind::Warning);

    // 3. BatchDone carrying a GPU fallback warning surfaces it as a Warning Toast.
    let mut app3 = TlStackApp::new_for_test();
    app3.is_batch_running = true;
    app3.tx
        .send(WorkerMsg::BatchDone {
            output_dir: PathBuf::new(),
            result: Box::new(Ok(RunReport {
                input_frames: 5,
                output_frames: 3,
                elapsed_secs: 1.5,
                avg_matched_stars: 40.0,
                avg_rms_error_px: 0.4,
                alignment_failures: 0,
                stage_timings: tlstack_core::StageTimings::default(),
                peak_rss_mb: None,
                output_paths: Vec::new(),
                frames_combined: 0,
                in_parts: false,
                meteor_report: None,
                kept_meteors: None,
                scan_mask_note: None,
                passthrough_frames: 0,
                exif_compensated_frames: 0,
                unmatched_keyframes: Vec::new(),
                compute_backend_used: "CPU (fallback)".to_string(),
                gpu_fallback_warning: Some("GPU unavailable — running on CPU (batch)".into()),
                plate_solutions: Vec::new(),
            star_colors: Vec::new(),
            star_correction: None,
            })),
        })
        .unwrap();
    app3.poll_messages(&egui::Context::default());
    let batch_toast = app3
        .toasts
        .visible()
        .iter()
        .find(|t| t.text.contains("GPU unavailable — running on CPU"))
        .expect("expected GPU fallback warning toast on BatchDone");
    assert!(batch_toast.kind == ToastKind::Warning);
}

#[test]
fn legacy_persisted_cpu_mode_migrates_once_to_auto_fastest() {
    // Legacy pre-v0.5.0 state (no `settings_version`, saved hidden `Cpu`) migrates to AutoFastest.
    let legacy: PersistedGuiState =
        serde_json::from_str(r#"{"compute":{"compute_mode":"Cpu"}}"#).unwrap();
    assert_eq!(legacy.settings_version, 0);
    let mut app = TlStackApp::new_for_test();
    app.restore_persisted(legacy);
    assert_eq!(app.compute.compute_mode, ComputeMode::AutoFastest);

    // Once saved at `CURRENT_SETTINGS_VERSION`, an explicit `Cpu` choice is preserved.
    app.compute.compute_mode = ComputeMode::Cpu;
    let saved = app.to_persisted_state();
    assert_eq!(saved.settings_version, CURRENT_SETTINGS_VERSION);
    let mut restored = TlStackApp::new_for_test();
    restored.restore_persisted(saved);
    assert_eq!(restored.compute.compute_mode, ComputeMode::Cpu);
}

fn write_test_catalog(dir: &Path, version: &str) {
    let n = 300usize;
    let mut state = 0x1234_5678_9abc_def0u64;
    let mut next_f64 = || {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((state >> 11) as f64) / ((1u64 << 53) as f64)
    };
    let mut vectors = Vec::with_capacity(n);
    let mut mag = Vec::with_capacity(n);
    for _ in 0..n {
        let z = next_f64() * 2.0 - 1.0;
        let phi = next_f64() * std::f64::consts::TAU;
        let r = (1.0 - z * z).max(0.0).sqrt();
        vectors.push([r * phi.cos(), r * phi.sin(), z]);
        mag.push(1.0 + next_f64() * 8.0);
    }
    let bp_rp = vec![0.5f64; n];
    let pm_ra = vec![0.0f64; n];
    let pm_dec = vec![0.0f64; n];
    let source = vec![0u8; n];
    tlstack_core::catalog::write_component(dir, &vectors, &mag, &bp_rp, &pm_ra, &pm_dec, &source, version)
        .unwrap();
}

fn poll_until(app: &mut TlStackApp, mut pred: impl FnMut(&CatalogStatus) -> bool) {
    let ctx = egui::Context::default();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        app.poll_messages(&ctx);
        if pred(&app.catalog_status) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for catalog status; got {:?}", app.catalog_status);
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn old_state_without_catalog_fields_loads() {
    let old: PersistedGuiState = serde_json::from_str(r#"{"show_mask_overlay":true}"#).unwrap();
    assert!(old.catalog_path.is_none());
    assert!(!old.catalog_licence_accepted);

    let mut app = TlStackApp::new_for_test();
    let path = PathBuf::from("custom_catalog_dir");
    app.catalog_path = Some(path.clone());
    app.catalog_licence_accepted = true;
    let json = serde_json::to_string(&app.to_persisted_state()).unwrap();
    let round_trip: PersistedGuiState = serde_json::from_str(&json).unwrap();
    assert_eq!(round_trip.catalog_path, Some(path));
    assert!(round_trip.catalog_licence_accepted);
}

#[test]
fn catalog_check_runs_off_the_ui_thread() {
    let dir = temp_frames_dir("catalog_ready", &[]);
    write_test_catalog(&dir, "gui-test-1");
    let mut app = TlStackApp::new_for_test();
    app.catalog_path = Some(dir.clone());
    app.start_catalog_check();
    assert!(matches!(app.catalog_status, CatalogStatus::Checking));
    poll_until(&mut app, |s| matches!(s, CatalogStatus::Ready { .. }));
    match &app.catalog_status {
        CatalogStatus::Ready { version, path, .. } => {
            assert_eq!(version, "gui-test-1");
            assert_eq!(path, &dir);
        }
        other => panic!("expected Ready, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn catalog_check_of_empty_folder_is_missing() {
    let dir = temp_frames_dir("catalog_empty", &[]);
    let mut app = TlStackApp::new_for_test();
    app.catalog_path = Some(dir.clone());
    app.start_catalog_check();
    poll_until(&mut app, |s| matches!(s, CatalogStatus::Missing));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn catalog_download_failure_sets_failed_and_keeps_ready_install() {
    let dir = temp_frames_dir("catalog_dl_fail", &[]);
    write_test_catalog(&dir, "gui-test-1");
    let mut app = TlStackApp::new_for_test();
    app.start_catalog_download_with(
        tlstack_core::catalog_download::CatalogSource {
            base_url: "http://127.0.0.1:9/".into(),
            manifest_sha256: "0".repeat(64),
            licence_sha256: "0".repeat(64),
        },
        dir.clone(),
    );
    poll_until(&mut app, |s| matches!(s, CatalogStatus::Failed(_)));
    assert!(app.catalog_cancel.is_none());
    let cat = tlstack_core::catalog::StarCatalog::open(&dir, false).unwrap();
    assert_eq!(cat.version, "gui-test-1");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn catalog_licence_dialog_shows_once() {
    let mut app = TlStackApp::new_for_test();
    app.catalog_licence_accepted = false;
    app.catalog_status = CatalogStatus::Missing;
    app.request_catalog_download();
    assert!(app.show_catalog_licence);
    assert!(matches!(app.catalog_status, CatalogStatus::Missing));
    assert!(app.catalog_cancel.is_none());
}

#[test]
fn a_missing_catalog_is_offered_once() {
    let mut app = TlStackApp::new_for_test();
    app.handle_catalog_checked(app.catalog_check_gen, CatalogStatus::Corrupt("bad".into()));
    assert!(!app.show_catalog_offer, "a damaged catalog is not a first start");
    app.handle_catalog_checked(app.catalog_check_gen, CatalogStatus::Missing);
    assert!(app.show_catalog_offer);
    app.answer_catalog_offer(false);
    assert!(!app.show_catalog_offer && !app.show_settings);

    let mut next = TlStackApp::new_for_test();
    next.restore_persisted(app.to_persisted_state());
    next.handle_catalog_checked(next.catalog_check_gen, CatalogStatus::Missing);
    assert!(!next.show_catalog_offer, "asked before");

    // Nothing is downloaded before the data licence is accepted.
    let mut app = TlStackApp::new_for_test();
    app.handle_catalog_checked(app.catalog_check_gen, CatalogStatus::Missing);
    app.answer_catalog_offer(true);
    assert!(app.show_settings && app.show_catalog_licence && !app.is_catalog_downloading());

    let mut app = TlStackApp::new_for_test();
    app.show_settings = true;
    app.handle_catalog_checked(app.catalog_check_gen, CatalogStatus::Missing);
    assert!(!app.show_catalog_offer, "Settings shows the download already");
}

type Texts = Vec<(String, egui::Pos2)>;
type Rects = Vec<(egui::Rect, egui::Color32)>;

/// Texts and filled rectangles of the settings window after it has settled.
fn draw_settings(app: &mut TlStackApp, height: f32) -> (Texts, Rects) {
    fn walk(shape: &egui::Shape, texts: &mut Texts, rects: &mut Rects) {
        match shape {
            egui::Shape::Vec(list) => list.iter().for_each(|s| walk(s, texts, rects)),
            egui::Shape::Text(t) => texts.push((t.galley.text().to_string(), t.pos)),
            egui::Shape::Rect(r) => rects.push((r.rect, r.fill)),
            _ => {}
        }
    }
    let ctx = egui::Context::default();
    crate::ui::icons::install_fonts(&ctx);
    crate::ui::theme::install(&ctx, app.theme);
    app.show_settings = true;
    app.gpu_probe_started = true;
    let mut out = None;
    for i in 0..8 {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, height))),
            time: Some(i as f64 * 0.1),
            ..Default::default()
        };
        out = Some(ctx.run(input, |ctx| app.show_settings_window(ctx)));
    }
    let (mut texts, mut rects) = (Vec::new(), Vec::new());
    for s in &out.unwrap().shapes {
        walk(&s.shape, &mut texts, &mut rects);
    }
    (texts, rects)
}

#[test]
fn settings_start_with_the_catalog_and_show_the_scroll_bar() {
    let mut app = TlStackApp::new_for_test();
    app.catalog_status = CatalogStatus::Missing;
    // The pointer is nowhere near the window.
    let (texts, rects) = draw_settings(&mut app, 600.0);
    let y = |part: &str| texts.iter().find(|(t, _)| t.to_lowercase().contains(part)).unwrap_or_else(|| panic!("{part}: {texts:?}")).1.y;
    assert!(y("star catalog") < y("compute backend"));
    let handle = rects.iter().any(|(r, fill)| r.width() > 3.0 && r.width() < 14.0 && r.height() > 100.0 && fill.a() > 60);
    assert!(handle, "no visible scroll bar: {rects:?}");
}

fn ready_catalog(tag: &str) -> CatalogStatus {
    let dir = temp_frames_dir(tag, &[]);
    write_test_catalog(&dir, "gui-test-1");
    let catalog = tlstack_core::catalog::StarCatalog::open(&dir, false).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    CatalogStatus::Ready { version: catalog.version.clone(), path: dir, catalog: Arc::new(catalog) }
}

#[test]
fn photometric_star_color_uses_the_catalog_once_it_is_ready() {
    let mut app = TlStackApp::new_for_test();
    app.catalog_status = CatalogStatus::Missing;
    app.cfg.astro.color_calibration_enabled = true;
    assert_eq!(app.cfg.astro.star_color_mode, StarColorMode::CatalogFree);
    assert!(app.build_effective_config().plate_solve.is_none());
    assert!(app.star_color_problem().is_none());

    let key = app.cfg.astro.cache_key();
    app.cfg.astro.star_color_mode = StarColorMode::Photometric;
    assert_ne!(app.cfg.astro.cache_key(), key, "the preview must follow the mode");
    assert!(app.build_effective_config().plate_solve.is_none());
    assert!(app.star_color_problem().unwrap().contains("Settings"));

    app.catalog_status = ready_catalog("catalog_star_color");
    app.optics_override.focal_length_mm = Some(24.0);
    let solve = app.build_effective_config().plate_solve.expect("catalog is ready");
    assert_eq!(solve.optics.focal_length_mm, Some(24.0));
    assert!(app.star_color_problem().is_none(), "nothing to explain before a preview exists");
    app.stacked_preview = Some(flat_image(10));
    assert!(app.star_color_problem().unwrap().contains("Preview Window"));
    app.star_color_refs = Some(Err("No star pattern matched the catalog.".into()));
    assert!(app.star_color_problem().unwrap().contains("No star pattern"));

    let dir = temp_frames_dir("queue_star_color", &["a1.png", "a2.png"]);
    app.add_folders_to_queue(vec![dir.clone()]);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(app.batch_queue[0].cfg.plate_solve.is_some(), "queued folders need the catalog too");

    // The mode is part of presets and saved state; the solve itself is not.
    let json = serde_json::to_string(&app.to_persisted_state()).unwrap();
    let mut restored = TlStackApp::new_for_test();
    restored.restore_persisted(serde_json::from_str(&json).unwrap());
    assert_eq!(restored.cfg.astro, app.cfg.astro);

    app.cfg.astro.color_calibration_enabled = false;
    assert!(app.build_effective_config().plate_solve.is_none());
}

#[test]
fn catalog_stale_check_result_is_ignored() {
    let mut app = TlStackApp::new_for_test();
    app.catalog_status = ready_catalog("catalog_stale");
    app.tx
        .send(WorkerMsg::CatalogChecked {
            gen: app.catalog_check_gen.wrapping_sub(1),
            status: CatalogStatus::Missing,
        })
        .unwrap();
    app.poll_messages(&egui::Context::default());
    assert!(matches!(app.catalog_status, CatalogStatus::Ready { .. }));
}

/// An app with `n` frames that exist only as names, in single image mode.
fn single_image_app(n: usize) -> TlStackApp {
    let mut app = TlStackApp::new_for_test();
    app.input_frames = (0..n).map(|i| PathBuf::from(format!("f{i}.tif"))).collect();
    app.frame_enabled = vec![true; n];
    app.output_mode = OutputMode::SingleImage;
    app
}

#[test]
fn single_image_reference_follows_the_open_frame() {
    let mut app = single_image_app(5);
    let ref_index = |app: &TlStackApp| app.build_effective_config().single_image.unwrap().ref_index;
    app.current_frame_idx = 3;
    app.frame_enabled[1] = false;
    assert_eq!(app.reference_enabled_pos(), Some(2));
    assert_eq!(ref_index(&app), Some(2));

    app.frame_enabled = vec![true, true, true, false, true];
    assert_eq!(app.reference_enabled_pos(), Some(2), "frames 2 and 4 are equally near: the earlier wins");
    app.frame_enabled = vec![true, false, false, false, true];
    assert_eq!(app.reference_enabled_pos(), Some(1), "frame 4 is nearest");
    app.frame_enabled = vec![false; 5];
    assert_eq!(app.reference_enabled_pos(), None);

    app.output_mode = OutputMode::Timelapse;
    assert!(app.build_effective_config().single_image.is_none());
}

fn last_toast(app: &TlStackApp) -> (ToastKind, String) {
    let t = app.toasts.visible().last().expect("a toast");
    (t.kind, t.text.clone())
}

#[test]
fn memory_shortfall_only_in_single_mode() {
    let mut app = single_image_app(20);
    app.frame_enabled[0] = false;
    assert!(app.single_image_shortfall(Some(0)).is_none(), "no image loaded yet: size unknown");
    app.current_image = Some(LinearImage::new_zeroed(1000, 1000));
    let need = 26 * 6 * 1_000_000u64; // 19 included frames + 7 working frames
    let reserve = 1u64 << 30;
    assert!(app.single_image_shortfall(Some(need + reserve)).is_none());
    assert!(app.single_image_shortfall(None).is_none());
    let short = app.single_image_shortfall(Some(need + reserve - 1)).expect("too little memory");
    assert_eq!((short.frames, short.required_mb), (19, need >> 20));
    assert_eq!(short.available_mb, (need + reserve - 1) >> 20);
    app.output_mode = OutputMode::Timelapse;
    assert!(app.single_image_shortfall(Some(0)).is_none());
}

#[test]
fn single_image_needs_two_frames_and_an_output_folder() {
    let mut app = single_image_app(3);
    app.cfg.write_sequence = false;
    app.output_dir = None;
    app.start_batch_stack();
    assert!(!app.is_batch_running);
    assert!(last_toast(&app).1.contains("output folder"));

    app.output_dir = Some(std::env::temp_dir());
    app.frame_enabled = vec![false, true, false];
    app.start_batch_stack();
    assert!(!app.is_batch_running);
    assert!(last_toast(&app).1.contains("at least 2 frames"));
    app.input_dir = Some(std::env::temp_dir());
    app.add_current_to_queue();
    assert!(app.batch_queue.is_empty());
}

#[test]
fn single_image_queues_without_timelapse_outputs() {
    let mut app = single_image_app(4);
    app.input_dir = Some(std::env::temp_dir());
    app.output_dir = Some(std::env::temp_dir());
    app.cfg.write_sequence = false;
    app.current_frame_idx = 3;
    assert!(app.any_output_enabled());
    app.add_current_to_queue();
    assert_eq!(app.batch_queue.len(), 1);
    assert_eq!(app.batch_queue[0].cfg.single_image.as_ref().unwrap().ref_index, Some(3));

    let dir = temp_frames_dir("single_queue", &["a1.png", "a2.png"]);
    app.add_folders_to_queue(vec![dir]);
    assert_eq!(app.batch_queue.len(), 2);
    assert_eq!(app.batch_queue[1].cfg.single_image.as_ref().unwrap().ref_index, None);

    app.output_mode = OutputMode::Timelapse;
    assert!(!app.any_output_enabled());
    app.add_current_to_queue();
    assert_eq!(app.batch_queue.len(), 2, "timelapse mode still needs an output");
}

#[test]
fn single_frame_folder_is_not_queued() {
    let mut app = single_image_app(0);
    let one = temp_frames_dir("single_one", &["a1.png"]);
    let two = temp_frames_dir("single_two", &["a1.png", "a2.png"]);
    app.add_folders_to_queue(vec![one.clone(), two]);
    assert_eq!(app.batch_queue.len(), 1);
    assert_eq!(app.batch_queue[0].input_frames.len(), 2);
    assert!(last_toast(&app).1.contains("skipped 1"), "{}", last_toast(&app).1);
    app.output_mode = OutputMode::Timelapse;
    app.add_folders_to_queue(vec![one]);
    assert_eq!(app.batch_queue.len(), 2, "one frame is fine for a timelapse, as before");
}

fn run_report(
    input_frames: usize,
    combined: usize,
    passthrough_frames: usize,
    in_parts: bool,
    star_correction: Option<StarCorrectionReport>,
) -> RunReport {
    RunReport {
        input_frames,
        output_frames: 1,
        elapsed_secs: 20.0,
        avg_matched_stars: 300.0,
        avg_rms_error_px: 0.4,
        alignment_failures: input_frames - combined,
        stage_timings: tlstack_core::StageTimings::default(),
        peak_rss_mb: None,
        output_paths: vec![PathBuf::from("out/stack_single_2.tif")],
        frames_combined: combined,
        in_parts,
        meteor_report: None,
        kept_meteors: None,
        scan_mask_note: None,
        passthrough_frames,
        exif_compensated_frames: 0,
        unmatched_keyframes: Vec::new(),
        compute_backend_used: "CPU".to_string(),
        gpu_fallback_warning: None,
        plate_solutions: Vec::new(),
        star_colors: Vec::new(),
        star_correction,
    }
}

#[test]
fn single_image_result_message() {
    let message_of = |combined: usize, passthrough_frames: usize, in_parts: bool| {
        let mut app = single_image_app(24);
        app.is_batch_running = true;
        let report = run_report(24, combined, passthrough_frames, in_parts, None);
        let done = WorkerMsg::BatchDone { output_dir: PathBuf::from("out"), result: Box::new(Ok(report)) };
        app.tx.send(done).unwrap();
        app.poll_messages(&egui::Context::default());
        assert!(!app.is_batch_running);
        last_toast(&app)
    };
    let message = |combined, passthrough| message_of(combined, passthrough, false);
    let (_, text) = message_of(24, 0, true);
    assert!(text.contains("processed in parts"), "{text}");
    let (kind, text) = message(24, 0);
    assert!(!text.contains("in parts"), "{text}");
    assert!(kind == ToastKind::Success && text.contains("24 frames combined"), "{text}");
    assert!(text.contains("stack_single_2.tif"), "{text}");
    let (kind, text) = message(20, 0);
    assert!(kind == ToastKind::Warning && text.contains("20 of 24 frames combined"), "{text}");
    let (kind, text) = message(1, 1);
    assert!(kind == ToastKind::Warning && text.contains("reference frame has too few stars"), "{text}");
}

#[test]
fn queue_reports_skipped_jobs() {
    let mut app = TlStackApp::new_for_test();
    app.is_batch_running = true;
    let summary = QueueSummary {
        jobs_completed: 1,
        total_output_frames: 1,
        total_meteor_layers: 0,
        elapsed_secs: 3.0,
        alignment_failures: 0,
        peak_rss_mb: None,
        skipped: vec!["Orion: Not enough memory".into()],
        remarks: Vec::new(),
    };
    app.tx.send(WorkerMsg::QueueDone(Ok(summary))).unwrap();
    app.poll_messages(&egui::Context::default());
    let (kind, text) = last_toast(&app);
    assert!(kind == ToastKind::Warning && text.contains("Orion: Not enough memory"), "{text}");
}

#[test]
fn queue_continues_after_unreadable_frame() {
    let mut app = small_timelapse_app("queue_bad_frame");
    app.add_current_to_queue();
    app.add_current_to_queue();
    let bad_dir = temp_frames_dir("queue_bad_in", &[]);
    let bad_file = bad_dir.join("broken.tif");
    std::fs::write(&bad_file, b"not a tiff").unwrap();
    let out1 = bad_dir.join("out1");
    let out2 = bad_dir.join("out2");
    let mut bad_frames = app.batch_queue[1].input_frames.clone();
    bad_frames[0] = bad_file;
    app.batch_queue[0].label = "BadJob".into();
    app.batch_queue[0].input_dir = bad_dir.clone();
    app.batch_queue[0].input_frames = bad_frames;
    app.batch_queue[0].output_dir = out1;
    app.batch_queue[1].label = "GoodJob".into();
    app.batch_queue[1].output_dir = out2;
    app.start_batch_queue();
    assert!(app.is_batch_running);
    wait_for_batch(&mut app);
    let (kind, text) = last_toast(&app);
    assert!(
        kind == ToastKind::Warning
            && text.contains("Queue done! 1 job(s)")
            && text.contains("BadJob")
            && text.contains("broken.tif"),
        "{text}"
    );
}

#[test]
fn queued_single_image_with_starless_reference_warns() {
    let dir = temp_frames_dir("single_starless", &[]);
    for i in 0..3 {
        let img = LinearImage::new_zeroed(64, 48);
        save_image(&img, &dir.join(format!("f{i}.tif")), OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
    }
    let mut app = single_image_app(0);
    app.add_folders_to_queue(vec![dir]);
    assert_eq!(app.batch_queue.len(), 1);
    app.start_batch_queue();
    let start = Instant::now();
    while app.is_batch_running {
        assert!(start.elapsed() < Duration::from_secs(60), "the queue did not finish");
        std::thread::sleep(Duration::from_millis(20));
        app.poll_messages(&egui::Context::default());
    }
    let (kind, text) = last_toast(&app);
    assert!(kind == ToastKind::Warning, "{text}");
    assert!(text.contains("1 of 3 frames") && text.contains("too few stars"), "{text}");
}

/// Three small starless frames on disk, loaded as the current sequence.
fn small_sequence_app(tag: &str) -> TlStackApp {
    let dir = temp_frames_dir(tag, &[]);
    let img = LinearImage::new_zeroed(64, 48);
    for i in 0..3 {
        save_image(&img, &dir.join(format!("f{i}.tif")), OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
    }
    let mut app = single_image_app(0);
    app.input_frames = (0..3).map(|i| dir.join(format!("f{i}.tif"))).collect();
    app.frame_enabled = vec![true; 3];
    app.output_dir = Some(dir.join("out"));
    app.input_dir = Some(dir);
    app.current_image = Some(img);
    app
}

/// Run `f` as if no RAM were free.
fn short_of_ram(f: impl FnOnce()) {
    tlstack_core::sysinfo::with_free_memory_for_test(0, f);
}

fn wait_for_batch(app: &mut TlStackApp) {
    let start = Instant::now();
    while app.is_batch_running {
        assert!(start.elapsed() < Duration::from_secs(60), "the run did not finish");
        std::thread::sleep(Duration::from_millis(20));
        app.poll_messages(&egui::Context::default());
    }
}

fn allows_parts(job: &BatchJob) -> bool {
    job.cfg.single_image.as_ref().unwrap().allow_parts
}

#[test]
fn parts_choice_starts_or_queues() {
    let mut app = small_sequence_app("parts_choice");
    short_of_ram(|| app.add_current_to_queue());
    let asked = app.memory_dialog.expect("the dialog opens");
    assert_eq!((asked.frames, asked.then), (3, AfterMemoryDialog::Queue));
    assert!(app.batch_queue.is_empty(), "nothing is queued before the answer");
    short_of_ram(|| app.process_in_parts());
    assert!(app.memory_dialog.is_none());
    assert_eq!(app.batch_queue.len(), 1);
    assert!(allows_parts(&app.batch_queue[0]));

    short_of_ram(|| app.start_batch_stack());
    assert_eq!(app.memory_dialog.map(|d| d.then), Some(AfterMemoryDialog::Run));
    assert!(!app.is_batch_running);
    short_of_ram(|| app.process_in_parts());
    assert!(app.memory_dialog.is_none() && app.is_batch_running);
    wait_for_batch(&mut app);
    let out = app.output_dir.clone().unwrap();
    assert!(out.join("stack_single.tif").is_file(), "{:?}", last_toast(&app));
    assert_eq!(app.batch_queue.len(), 1, "a run does not touch the queue");
}

#[test]
fn parts_need_disk_space() {
    let short = MemoryShortfall {
        frames: 10,
        required_mb: 9000,
        available_mb: 100,
        disk_mb: 5000,
        free_disk_mb: Some(5000 + 1024),
        then: AfterMemoryDialog::Run,
    };
    assert!(short.can_process_in_parts());
    assert!(MemoryShortfall { free_disk_mb: None, ..short }.can_process_in_parts());
    let full = MemoryShortfall { free_disk_mb: Some(5000 + 1023), ..short };
    assert!(!full.can_process_in_parts());
    let mut app = small_sequence_app("parts_disk");
    app.memory_dialog = Some(full);
    app.process_in_parts();
    assert!(!app.is_batch_running && app.memory_dialog == Some(full));
}

#[test]
fn queued_single_images_allow_parts() {
    let mut app = small_sequence_app("parts_queue");
    app.add_current_to_queue();
    assert!(app.memory_dialog.is_none(), "it fits right now");
    let dir = temp_frames_dir("parts_folder", &["a1.png", "a2.png"]);
    app.add_folders_to_queue(vec![dir]);
    assert_eq!(app.batch_queue.len(), 2);
    assert!(app.batch_queue.iter().all(allows_parts));
}

#[test]
fn memory_error_reopens_the_dialog() {
    let mut app = small_sequence_app("parts_shrunk");
    app.is_batch_running = true;
    app.toasts.clear_run_results();
    let before = app.toasts.visible().len();
    app.tx.send(WorkerMsg::MemoryShort { frames: 3, required_mb: 70, available_mb: 5 }).unwrap();
    app.poll_messages(&egui::Context::default());
    assert!(!app.is_batch_running);
    let asked = app.memory_dialog.expect("the dialog opens");
    assert_eq!((asked.frames, asked.required_mb, asked.available_mb), (3, 70, 5));
    assert_eq!(asked.then, AfterMemoryDialog::Run);
    assert_eq!(app.toasts.visible().len(), before, "no error message on top");
}

#[test]
fn gamma_and_watermark_are_off_only_when_everything_is_fits() {
    let mut app = single_image_app(1);
    assert!(!app.fits_only_output(), "TIFF uses both");
    app.cfg.output_format = OutputFormat::Fits32;
    assert!(app.fits_only_output());
    app.output_mode = OutputMode::Timelapse;
    app.cfg.write_sequence = true;
    app.enable_video = false;
    app.enable_meteor_tiff = false;
    assert!(app.fits_only_output() && app.gamma_unused());
    app.enable_meteor_tiff = true;
    assert!(!app.gamma_unused(), "meteor layers use the gamma");
    app.enable_video = true;
    assert!(!app.fits_only_output(), "video still uses both");
}

/// A program that cannot exist, so that no test starts an installed RC Astro.
fn no_rc_astro() -> PathBuf {
    std::env::temp_dir().join("tlstack_no_such_rc_astro")
}

#[test]
fn rc_astro_is_off_until_the_switch_is_on() {
    let old: PersistedGuiState = serde_json::from_str(r#"{"show_mask_overlay":true}"#).unwrap();
    assert!(!old.rc_astro_on && old.rc_astro_path.is_none() && !old.preset.rc_astro.is_active());

    let mut app = TlStackApp::new_for_test();
    app.rc_astro_path = Some(no_rc_astro());
    app.start_rc_astro_check();
    assert!(matches!(app.rc_astro_status, RcAstroStatus::Unknown), "nothing is looked for");
    app.cfg.rc_astro.nxt_enabled = true;
    assert!(app.build_effective_config().rc_astro_exe.is_none());
    assert_eq!(app.section_summary(crate::panels::sidebar::Section::Astro), "Off");

    app.rc_astro_on = true;
    let cfg = app.build_effective_config();
    assert!(cfg.rc_astro_exe.is_some(), "a missing program must stop the run, not be skipped");
    assert!(cfg.rc_astro.nxt_enabled);
    assert_eq!(app.section_summary(crate::panels::sidebar::Section::Astro), "NXT");

    let json = serde_json::to_string(&app.to_persisted_state()).unwrap();
    let mut restored = TlStackApp::new_for_test();
    restored.restore_persisted(serde_json::from_str(&json).unwrap());
    assert!(restored.rc_astro_on);
    assert_eq!(restored.rc_astro_path, app.rc_astro_path);
    assert_eq!(restored.cfg.rc_astro, app.cfg.rc_astro);
}

#[test]
fn rc_astro_reaches_queued_folders() {
    let dir = temp_frames_dir("rc_queue", &["a.png", "b.png", "c.png"]);
    let mut app = TlStackApp::new_for_test();
    app.cfg.rc_astro.bxt_enabled = true;
    app.add_folders_to_queue(vec![dir.clone()]);
    app.rc_astro_on = true;
    app.rc_astro_path = Some(no_rc_astro());
    app.add_folders_to_queue(vec![dir.clone()]);
    let exe: Vec<bool> = app.batch_queue.iter().map(|j| j.cfg.rc_astro_exe.is_some()).collect();
    assert_eq!(exe, [false, true]);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn rc_astro_changes_make_the_preview_outdated() {
    let mut app = TlStackApp::new_for_test();
    app.rc_astro_on = true;
    app.cfg.rc_astro.nxt_enabled = true;
    assert!(!app.rc_astro_preview_outdated(), "there is no preview yet");
    app.stacked_preview = Some(flat_image(10));
    assert!(app.rc_astro_preview_outdated());
    app.preview_rc_astro = app.rc_astro_in_use();
    assert!(!app.rc_astro_preview_outdated());
    app.cfg.rc_astro.bxt_sharpen = 0.5;
    assert!(!app.rc_astro_preview_outdated(), "BXT is off, so its slider does not count");
    app.cfg.rc_astro.nxt_denoise = 0.3;
    assert!(app.rc_astro_preview_outdated());
}

#[test]
fn switching_rc_astro_off_says_that_the_preview_is_outdated() {
    fn text(shape: &egui::Shape) -> String {
        match shape {
            egui::Shape::Text(t) => format!("{}\n", t.galley.text()),
            egui::Shape::Vec(v) => v.iter().map(text).collect(),
            _ => String::new(),
        }
    }
    let shown = |app: &mut TlStackApp| {
        let ctx = egui::Context::default();
        crate::ui::icons::install_fonts(&ctx);
        let input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 4000.0))),
            ..Default::default()
        };
        let draw = |ctx: &egui::Context, app: &mut TlStackApp| {
            egui::CentralPanel::default().show(ctx, |ui| app.section_astro(ui));
        };
        let _ = ctx.run(input(), |ctx| draw(ctx, app));
        let out = ctx.run(input(), |ctx| draw(ctx, app));
        out.shapes.iter().map(|s| text(&s.shape)).collect::<String>()
    };
    let (outdated, run_first) = ("RC Astro settings changed", "Run Preview Window to see these");
    let mut app = TlStackApp::new_for_test();
    app.rc_astro_on = true;
    app.cfg.rc_astro.nxt_enabled = true;
    assert!(shown(&mut app).contains(run_first), "there is no preview yet");
    app.stacked_preview = Some(flat_image(10));
    app.preview_rc_astro = app.rc_astro_in_use();
    let now = shown(&mut app);
    assert!(!now.contains(outdated) && !now.contains(run_first), "{now}");
    app.rc_astro_on = false;
    assert!(shown(&mut app).contains(outdated), "the processed preview is still on the screen");
}

#[test]
fn a_preset_with_rc_astro_says_when_it_is_left_out() {
    let mut preset = StackPreset::default();
    preset.rc_astro.nxt_enabled = true;
    let mut app = TlStackApp::new_for_test();
    app.apply_stack_preset(&preset);
    app.note_rc_astro_left_out();
    assert!(app.toasts.visible().iter().any(|t| t.text.contains("RC Astro")));

    let mut app = TlStackApp::new_for_test();
    app.rc_astro_on = true;
    app.apply_stack_preset(&preset);
    app.note_rc_astro_left_out();
    assert!(app.toasts.visible().is_empty());
}

#[test]
fn only_the_latest_rc_astro_check_counts() {
    let mut app = TlStackApp::new_for_test();
    app.rc_astro_check_gen = 5;
    app.handle_rc_astro_checked(4, RcAstroStatus::Failed("old".into()));
    assert!(matches!(app.rc_astro_status, RcAstroStatus::Unknown));
    let info = tlstack_core::RcAstroInfo { version: "2.7.0".into(), schema: 6, bxt: true, nxt: false };
    app.handle_rc_astro_checked(5, RcAstroStatus::Ready(info));
    assert_eq!(app.rc_astro_status.licences(), (true, false));
}

/// Run the canvas with these pointer events, one step per frame.
fn drive_canvas(app: &mut TlStackApp, steps: &[&[egui::Event]]) {
    let ctx = egui::Context::default();
    crate::ui::icons::install_fonts(&ctx);
    crate::ui::theme::install(&ctx, app.theme);
    let idle: &[egui::Event] = &[];
    let warm_up = [idle, idle, idle];
    for (i, events) in warm_up.iter().chain(steps).enumerate() {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 600.0))),
            time: Some(i as f64 * 0.016),
            events: events.to_vec(),
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            app.rebuild_textures_if_needed(ctx);
            app.show_canvas(ctx);
        });
    }
}

fn button(x: f32, y: f32, pressed: bool) -> egui::Event {
    egui::Event::PointerButton {
        pos: egui::pos2(x, y),
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    }
}

fn canvas_app() -> TlStackApp {
    let mut app = TlStackApp::new_for_test();
    app.input_frames = vec![PathBuf::from("a.png")];
    app.current_image = Some(LinearImage::new_zeroed(900, 600));
    app.textures_dirty = true;
    app
}

#[test]
fn a_fast_drag_moves_the_split_line() {
    let mut app = canvas_app();
    app.stacked_preview = Some(LinearImage::new_zeroed(900, 600));
    app.view_mode = PreviewViewMode::Split;
    app.split_pos = 0.5;
    app.zoom = 3.0;
    let to = |x| egui::Event::PointerMoved(egui::pos2(x, 300.0));
    drive_canvas(&mut app, &[&[to(445.0)], &[button(445.0, 300.0, true)], &[to(600.0)], &[to(700.0)], &[button(700.0, 300.0, false)]]);
    assert!(app.split_pos > 0.55, "split at {}", app.split_pos);
    assert_eq!(app.pan, egui::Vec2::ZERO, "the picture must not move instead");
}

#[test]
fn a_fast_brush_stroke_has_no_gaps() {
    let mut app = canvas_app();
    app.cfg.stack.ground_mode = GroundMode::ReferenceOnly;
    app.sky_mask = Some(SkyMask { width: 900, height: 600, alpha: vec![0.0; 900 * 600] });
    app.tool = CanvasTool::PaintSky;
    app.brush_radius_norm = 0.02;
    let to = |x| egui::Event::PointerMoved(egui::pos2(x, 300.0));
    drive_canvas(&mut app, &[&[to(100.0)], &[button(100.0, 300.0, true)], &[to(400.0)], &[to(800.0)], &[button(800.0, 300.0, false)], &[]]);
    let mask = app.sky_mask.as_ref().unwrap();
    let gaps = (110..790).filter(|x| mask.get(*x, 300) < 0.99).count();
    assert_eq!(gaps, 0);
    assert_eq!(app.mask_undo_stack.len(), 1, "one stroke is one undo step");
    assert!(app.mask_painted.is_none() && !app.mask_stroke_active);
}

#[test]
fn an_old_preview_is_marked_when_astro_settings_change() {
    let mut app = TlStackApp::new_for_test();
    app.cfg.astro.star_shape_enabled = true;
    assert!(app.astro_preview_outdated().is_none(), "there is no preview yet");
    app.cfg.astro.star_shape_enabled = false;
    send_star_preview(&mut app, 10, None, None);
    assert!(app.astro_preview_outdated().is_none());
    app.cfg.astro.star_shape_enabled = true;
    assert!(app.astro_preview_outdated().is_some_and(|(_, new_stack)| new_stack));
    app.cfg.astro.star_shape_enabled = false;

    // RC Astro switched off in Settings: the processed picture is still on screen.
    app.rc_astro_on = true;
    app.cfg.rc_astro.nxt_enabled = true;
    app.preview_rc_astro = app.rc_astro_in_use();
    assert!(app.astro_preview_outdated().is_none());
    app.rc_astro_on = false;
    assert!(app.astro_preview_outdated().is_some_and(|(_, new_stack)| new_stack));
    app.preview_rc_astro = app.rc_astro_in_use();

    // Other options redraw by themselves, unless Auto is off.
    app.schedule_preview_refresh();
    assert!(app.astro_preview_outdated().is_none());
    app.auto_preview = false;
    assert!(app.astro_preview_outdated().is_some_and(|(_, new_stack)| !new_stack));
}

#[test]
fn the_resolution_follows_the_zoom_up_to_100_percent() {
    let ctx = egui::Context::default();
    let mut app = TlStackApp::new_for_test();
    let step = |app: &mut TlStackApp, now: f64, events: Vec<egui::Event>| {
        app.now = now;
        let input = egui::RawInput { events, max_texture_side: Some(8192), ..Default::default() };
        let _ = ctx.run(input, |ctx| {
            app.follow_zoom_with_resolution(ctx);
            app.rebuild_textures_if_needed(ctx);
        });
        app.preview_resolution().unwrap()
    };
    app.current_image = Some(LinearImage::new_zeroed(3000, 2000));
    app.last_viewport_size = egui::vec2(900.0, 600.0);
    app.textures_dirty = true;
    let proxy = (app.compute.effective_proxy_max_dim(), 3000);

    // Fitted to the window: the reduced preview stays.
    assert_eq!(step(&mut app, 0.0, vec![]), proxy);
    assert_eq!(step(&mut app, 5.0, vec![]), proxy);

    // The photo is 3000 px wide in a 900 px viewport: zoom 1.9 shows 1710 px, zoom 2.5 2250 px.
    app.zoom = 1.9;
    assert_eq!(step(&mut app, 5.1, vec![]), proxy);
    assert_eq!(step(&mut app, 5.4, vec![]), (1800, 3000));
    app.zoom = 2.5;
    assert_eq!(step(&mut app, 5.5, vec![]), (1800, 3000));
    assert_eq!(step(&mut app, 5.8, vec![]), (2400, 3000));
    // Back to the whole picture: the fast preview again.
    app.fit_view();
    step(&mut app, 5.85, vec![]);
    assert_eq!(step(&mut app, 5.95, vec![]), (2400, 3000));
    assert_eq!(step(&mut app, 5.99 + 0.1, vec![]), proxy);

    // 1:1 waits for a still picture, then loads the full resolution.
    app.actual_pixels_view(&ctx);
    assert_eq!(step(&mut app, 6.2, vec![]), proxy);
    assert_eq!(step(&mut app, 6.3, vec![]), proxy);
    assert_eq!(step(&mut app, 6.5, vec![]), (3000, 3000));

    // A slider drag uses the reduced preview until the button is released.
    app.textures_dirty = true;
    assert_eq!(step(&mut app, 7.0, vec![button(5.0, 5.0, true)]), proxy);
    assert_eq!(step(&mut app, 9.0, vec![]), proxy);
    assert_eq!(step(&mut app, 9.1, vec![button(5.0, 5.0, false)]), proxy);
    assert_eq!(step(&mut app, 9.6, vec![]), (3000, 3000));

    // With Auto off, a waiting change is not applied behind the user's back.
    app.auto_preview = false;
    app.schedule_preview_refresh();
    app.textures_dirty = true;
    assert_eq!(step(&mut app, 10.0, vec![]), proxy);
    assert_eq!(step(&mut app, 12.0, vec![]), proxy);

    // Refresh loads everything at any zoom, and it stays.
    app.refresh_preview_now();
    app.auto_preview = true;
    app.fit_view();
    assert_eq!(step(&mut app, 13.0, vec![]), (3000, 3000));
    assert_eq!(step(&mut app, 15.0, vec![]), (3000, 3000));
}

/// Not a check: prints how long one redraw blocks the window. Run with `--ignored --nocapture`.
#[test]
#[ignore = "prints timings"]
fn time_of_a_high_resolution_redraw() {
    let (w, h) = (6048u32, 4032u32);
    let mut img = LinearImage::new_zeroed(w, h);
    for (i, v) in img.data.iter_mut().enumerate() {
        *v = ((i as u64 * 2_654_435_761) >> 7) as u16 / 4;
    }
    for (name, develop, astro) in [("plain", false, false), ("develop", true, false), ("develop + astro", true, true)] {
        let mut app = TlStackApp::new_for_test();
        app.cfg.develop.enabled = develop;
        app.cfg.develop.exposure = 0.5;
        app.cfg.astro.star_reduction_enabled = astro;
        app.preview_full_res = true;
        for percent in [30, 50, 100] {
            app.preview_res_limit = w * percent / 100;
            let t = std::time::Instant::now();
            app.build_preview_rgb(StageId::DecodedProxy, 1, &img, 16384, None);
            let one = t.elapsed().as_millis();
            app.build_stacked_preview_rgb(&img, 16384, None);
            eprintln!("{name}, {percent}%: original {one} ms, with stack {} ms", t.elapsed().as_millis());
        }
    }
}

#[test]
fn the_tools_popup_rotates_and_stays_open() {
    let ctx = egui::Context::default();
    crate::ui::icons::install_fonts(&ctx);
    let mut app = TlStackApp::new_for_test();
    let id = egui::Id::new("orientation_tools");
    let mut time = 0.0;
    let mut frame = |app: &mut TlStackApp, events: Vec<egui::Event>| {
        time += 0.1;
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 400.0));
        let _ = ctx.run(egui::RawInput { screen_rect: Some(screen), time: Some(time), events, ..Default::default() }, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| app.show_orientation_tools(ui));
        });
        ctx.memory(|m| (m.is_popup_open(id), m.area_rect(id)))
    };
    let mut click = |app: &mut TlStackApp, at: egui::Pos2| {
        frame(app, vec![egui::Event::PointerMoved(at)]);
        frame(app, vec![button(at.x, at.y, true)]);
        frame(app, vec![button(at.x, at.y, false)]);
        frame(app, vec![])
    };
    let tools = egui::pos2(20.0, 20.0);
    let (open, area) = click(&mut app, tools);
    assert!(open);
    let first = area.unwrap().center_top() + egui::vec2(0.0, 18.0);
    let mut want = app.cfg.orientation;
    want.rotate_ccw();
    assert!(click(&mut app, first).0, "it stays open for the next click");
    assert_eq!(app.cfg.orientation, want);
    assert!(app.textures_dirty && app.mask_tex_dirty);
    assert!(!click(&mut app, tools).0, "the Tools button closes it");
}

#[test]
fn a_single_image_preview_stacks_the_included_frames_unless_the_user_chooses() {
    let mut app = TlStackApp::new_for_test();
    app.input_frames = (0..100).map(|i| PathBuf::from(format!("{i}.nef"))).collect();
    app.frame_enabled = (0..100).map(|i| (40..48).contains(&i)).collect();
    app.current_frame_idx = 44;
    app.cfg.window_size = 3;
    assert_eq!(app.preview_window_original_indices(), HashSet::from([43, 44, 45]));

    app.output_mode = OutputMode::SingleImage;
    assert_eq!(app.preview_window_original_indices(), (40..48).collect());
    app.set_preview_count(5);
    assert_eq!(app.preview_window_original_indices(), (42..47).collect());
    app.frame_enabled.fill(true);
    assert_eq!(app.preview_count(), 5);
    app.set_preview_count(app.default_preview_count());
    assert_eq!(app.preview_count(), 20, "a long sequence gets a quick preview");

    // Timelapse has its own number and follows the window size.
    app.output_mode = OutputMode::Timelapse;
    app.cfg.window_size = 7;
    assert_eq!(app.preview_count(), 7);
}

/// Draws everything below the top bar; returns the last frame's cut-off buttons and the width of
/// the frames panel.
fn draw_main_area(app: &mut TlStackApp, ctx: &egui::Context, width: f32, steps: &[Vec<egui::Event>]) -> (Vec<String>, f32) {
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 700.0));
    for events in steps {
        let input = egui::RawInput {
            screen_rect: Some(screen),
            events: events.clone(),
            max_texture_side: Some(8192),
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            app.rebuild_textures_if_needed(ctx);
            app.show_main_area(ctx);
        });
    }
    let shown: Vec<egui::WidgetRect> = ctx.viewport(|v| {
        let all = v.prev_pass.widgets.layers().flat_map(|(_, widgets)| widgets.iter());
        all.filter(|w| w.sense.senses_click() && w.rect.width() > 1.0).copied().collect()
    });
    let mut cut: Vec<String> = shown
        .iter()
        .filter(|w| w.interact_rect.width() < w.rect.width() - 1.0)
        .map(|w| format!("{:?} visible {:?}", w.rect, w.interact_rect))
        .collect();
    // Two buttons on top of each other; one inside another (a row and its checkbox) is fine.
    for (i, a) in shown.iter().enumerate() {
        for b in &shown[i + 1..] {
            let both = a.interact_rect.intersect(b.interact_rect);
            let nested = a.rect.expand(1.0).contains_rect(b.rect) || b.rect.expand(1.0).contains_rect(a.rect);
            if both.width() > 2.0 && both.height() > 2.0 && !nested {
                cut.push(format!("{:?} overlaps {:?}", a.rect, b.rect));
            }
        }
    }
    let panel = egui::containers::panel::PanelState::load(ctx, egui::Id::new("frames_panel")).unwrap();
    (cut, panel.rect.width())
}

fn wide_ui_app() -> (TlStackApp, egui::Context) {
    let ctx = egui::Context::default();
    crate::ui::icons::install_fonts(&ctx);
    let mut app = canvas_app();
    crate::ui::theme::install(&ctx, app.theme);
    app.input_frames = (0..648).map(|i| PathBuf::from(format!("SHZ_{i:04}.NEF"))).collect();
    app.frame_enabled = vec![true; 648];
    app.current_frame_idx = 302;
    app.show_frames_panel = true;
    app.output_mode = OutputMode::SingleImage;
    app.stacked_preview = Some(LinearImage::new_zeroed(900, 600));
    (app, ctx)
}

#[test]
fn no_button_is_cut_off_in_the_smallest_window() {
    for width in [960.0, 1100.0, 1320.0, 1900.0] {
        let (mut app, ctx) = wide_ui_app();
        let (cut, _) = draw_main_area(&mut app, &ctx, width, &vec![vec![]; 20]);
        assert!(cut.is_empty(), "window {width}: {cut:#?}");
    }
}

#[test]
fn the_frames_panel_keeps_its_width_and_can_be_resized() {
    let (mut app, ctx) = wide_ui_app();
    let (_, start) = draw_main_area(&mut app, &ctx, 1500.0, &vec![vec![]; 60]);
    assert!(start < 225.0, "the panel grew by itself to {start}");
    let drag = |from: f32, to: f32| {
        let at = |x| egui::Event::PointerMoved(egui::pos2(x, 400.0));
        let mut steps = vec![vec![at(from)], vec![button(from, 400.0, true)], vec![at((from + to) / 2.0)], vec![at(to)]];
        steps.push(vec![button(to, 400.0, false)]);
        steps.extend(vec![vec![]; 20]);
        steps
    };
    let (_, wide) = draw_main_area(&mut app, &ctx, 1500.0, &drag(1500.0 - start, 1100.0));
    assert!((wide - 400.0).abs() < 12.0, "wider: {wide}");
    let (_, slim) = draw_main_area(&mut app, &ctx, 1500.0, &drag(1500.0 - wide, 1270.0));
    assert!((slim - 230.0).abs() < 12.0, "narrower: {slim}");
}

/// A timelapse of three small frames that writes an image sequence.
fn small_timelapse_app(tag: &str) -> TlStackApp {
    let mut app = small_sequence_app(tag);
    app.output_mode = OutputMode::Timelapse;
    app.cfg.write_sequence = true;
    app.enable_video = false;
    app.enable_meteor_tiff = false;
    app
}

fn planned_files(app: &TlStackApp) -> Vec<PathBuf> {
    let out = app.output_dir.clone().unwrap();
    app.build_effective_config_for_output(Some(&out)).output_files(3, &out).unwrap()
}

#[test]
fn a_timelapse_asks_before_it_replaces_files() {
    let mut app = small_timelapse_app("overwrite_run");
    app.start_batch_stack();
    assert!(app.is_batch_running && app.overwrite_dialog.is_none(), "nothing to replace yet");
    wait_for_batch(&mut app);
    let files = planned_files(&app);
    let out = app.output_dir.clone().unwrap();
    let mut on_disk: Vec<PathBuf> = std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().path()).collect();
    on_disk.sort();
    assert_eq!(files, on_disk, "the check knows exactly the files a run writes");

    std::fs::write(&files[0], b"keep me").unwrap();
    app.start_batch_stack();
    assert!(!app.is_batch_running);
    let ask = app.overwrite_dialog.clone().expect("the dialog opens");
    assert_eq!((ask.files.clone(), ask.existing, ask.shared), (files.clone(), files.len(), 0));
    assert_eq!(std::fs::read(&files[0]).unwrap(), b"keep me");

    // Another file is at risk by the time the user agrees: ask again.
    app.cfg.output_prefix = "other_".into();
    let other = planned_files(&app).remove(0);
    std::fs::write(&other, b"new").unwrap();
    app.replace_files_and_run();
    assert!(!app.is_batch_running);
    assert_eq!(app.overwrite_dialog.as_ref().unwrap().files, vec![other.clone()]);
    app.replace_files_and_run();
    assert!(app.is_batch_running && app.overwrite_dialog.is_none());
    wait_for_batch(&mut app);
    assert_ne!(std::fs::read(&other).unwrap(), b"new");
    assert_eq!(std::fs::read(&files[0]).unwrap(), b"keep me");
}

/// A file that exists but is no program: enough where nothing is encoded.
fn some_ffmpeg() -> PathBuf {
    std::env::current_exe().unwrap()
}

fn no_ffmpeg() -> PathBuf {
    std::env::temp_dir().join("tlstack_no_such_ffmpeg")
}

fn toast_text(app: &TlStackApp) -> String {
    app.toasts.visible().iter().map(|t| t.text.clone()).collect::<Vec<_>>().join("\n")
}

#[test]
fn without_ffmpeg_the_images_are_written_and_the_video_is_reported() {
    let mut app = small_timelapse_app("no_ffmpeg_run");
    app.enable_video = true;
    app.ffmpeg_path = Some(no_ffmpeg());
    app.start_batch_stack();
    assert!(app.is_batch_running && toast_text(&app).contains("no video is written"));
    wait_for_batch(&mut app);
    assert!(toast_text(&app).contains("no video: FFmpeg was not found"), "{}", toast_text(&app));
    let names: Vec<String> = std::fs::read_dir(app.output_dir.as_ref().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert!(!names.is_empty() && names.iter().all(|n| n.ends_with(".tif")), "{names:?}");
    assert!(app.enable_video, "the setting stays");
}

#[test]
fn a_video_alone_does_not_start_without_ffmpeg() {
    let mut app = small_timelapse_app("no_ffmpeg_only");
    app.enable_video = true;
    app.cfg.write_sequence = false;
    app.ffmpeg_path = Some(no_ffmpeg());
    app.start_batch_stack();
    assert!(!app.is_batch_running && app.show_settings && app.ffmpeg_needs_install());

    let progress = tlstack_core::catalog_download::DownloadProgress { done_bytes: 1, total_bytes: 2, file: "x".into() };
    app.ffmpeg_status = FfmpegStatus::Downloading(progress);
    app.start_batch_stack();
    assert!(!app.is_batch_running && app.is_ffmpeg_downloading(), "the download is not forgotten");

    app.show_settings = false;
    app.add_current_to_queue();
    app.start_batch_queue();
    assert!(!app.is_batch_running && app.show_settings);
}

#[test]
fn the_queue_goes_on_without_ffmpeg_and_uses_the_program_of_now() {
    let mut app = small_timelapse_app("no_ffmpeg_queue");
    app.ffmpeg_path = Some(some_ffmpeg());
    app.enable_video = true;
    app.cfg.write_sequence = false;
    app.add_current_to_queue();
    app.enable_video = false;
    app.cfg.write_sequence = true;
    app.add_current_to_queue();
    app.ffmpeg_path = Some(no_ffmpeg());
    app.start_batch_queue();
    assert!(app.is_batch_running);
    wait_for_batch(&mut app);
    let text = toast_text(&app);
    assert!(text.contains("Queue done! 1 job(s)") && text.contains("the video needs FFmpeg"), "{text}");
}

#[test]
fn the_chosen_ffmpeg_is_kept_and_checked() {
    let old: PersistedGuiState = serde_json::from_str(r#"{"show_mask_overlay":true}"#).unwrap();
    assert!(old.ffmpeg_path.is_none());
    let mut app = TlStackApp::new_for_test();
    app.ffmpeg_path = Some(no_ffmpeg());
    let json = serde_json::to_string(&app.to_persisted_state()).unwrap();
    let mut restored = TlStackApp::new_for_test();
    restored.restore_persisted(serde_json::from_str(&json).unwrap());
    assert_eq!(restored.ffmpeg_path, app.ffmpeg_path);
    assert_eq!(app.build_effective_config().ffmpeg_exe, app.ffmpeg_path);

    app.start_ffmpeg_check();
    let start = Instant::now();
    while matches!(app.ffmpeg_status, FfmpegStatus::Checking) {
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(10));
        app.poll_messages(&egui::Context::default());
    }
    assert!(matches!(app.ffmpeg_status, FfmpegStatus::Missing), "no silent fallback to another one");
    app.handle_ffmpeg_checked(0, FfmpegStatus::Checking);
    assert!(app.ffmpeg_needs_install(), "an old answer is dropped");
}

#[test]
fn a_failed_ffmpeg_download_is_reported_and_keeps_the_chosen_program() {
    let mut app = TlStackApp::new_for_test();
    app.ffmpeg_path = Some(no_ffmpeg());
    let source = tlstack_core::ffmpeg::FfmpegSource {
        base_url: "http://127.0.0.1:9/".into(),
        file: "x.zip".into(),
        sha256: String::new(),
        summary: "",
    };
    let dir = temp_frames_dir("ffmpeg_dl_fail", &[]);
    app.start_ffmpeg_install_with(source, dir.join("ffmpeg"));
    assert!(app.is_ffmpeg_downloading());
    let start = Instant::now();
    while app.is_ffmpeg_downloading() {
        assert!(start.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(10));
        app.poll_messages(&egui::Context::default());
    }
    assert!(matches!(app.ffmpeg_status, FfmpegStatus::Failed(_)) && app.ffmpeg_cancel.is_none());
    assert_eq!(app.ffmpeg_path, Some(no_ffmpeg()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn video_and_meteor_files_are_checked_too() {
    let mut app = small_timelapse_app("overwrite_video");
    app.ffmpeg_path = Some(some_ffmpeg());
    app.cfg.write_sequence = false;
    app.enable_video = true;
    app.enable_meteor_tiff = true;
    let files = planned_files(&app);
    assert_eq!(files.len(), 2);
    std::fs::create_dir_all(app.output_dir.as_ref().unwrap()).unwrap();
    for file in &files {
        std::fs::write(file, b"old").unwrap();
    }
    app.start_batch_stack();
    assert!(!app.is_batch_running);
    assert_eq!(app.overwrite_dialog.as_ref().unwrap().files, files);
}

#[test]
fn the_queue_asks_about_old_files_and_about_jobs_that_share_files() {
    let mut app = small_timelapse_app("overwrite_queue");
    app.add_current_to_queue();
    app.add_current_to_queue();
    let files = planned_files(&app);
    app.start_batch_queue();
    let ask = app.overwrite_dialog.clone().expect("both jobs write the same files");
    assert_eq!((ask.files.len(), ask.existing, ask.shared, ask.queue), (files.len(), 0, files.len(), true));

    // Another spelling of the folder is still the same folder.
    if cfg!(windows) {
        let job = app.batch_queue.last_mut().unwrap();
        job.output_dir = PathBuf::from(job.output_dir.to_string_lossy().to_uppercase());
        app.start_batch_queue();
        assert_eq!(app.overwrite_dialog.as_ref().unwrap().shared, files.len());
    }

    // A question that is still open goes away once a run needs none.
    app.batch_queue.pop();
    app.start_batch_queue();
    assert!(app.is_batch_running && app.overwrite_dialog.is_none(), "one job, no old files");
    wait_for_batch(&mut app);
    app.start_batch_queue();
    assert!(!app.is_batch_running);
    assert_eq!(app.overwrite_dialog.as_ref().unwrap().existing, files.len());
    app.replace_files_and_run();
    assert!(app.is_batch_running);
    wait_for_batch(&mut app);
}

#[test]
fn a_run_never_writes_over_the_photos_it_stacks() {
    let mut app = small_timelapse_app("overwrite_input");
    let dir = app.input_dir.clone().unwrap();
    app.output_dir = Some(dir.clone());
    let clash = planned_files(&app).remove(0);
    std::fs::rename(dir.join("f0.tif"), &clash).unwrap();
    app.input_frames[0] = clash.clone();
    let before = std::fs::read(&clash).unwrap();
    app.start_batch_stack();
    assert!(!app.is_batch_running && app.overwrite_dialog.is_none());
    let (kind, text) = last_toast(&app);
    assert!(kind == ToastKind::Error && text.contains("photo that is being stacked"), "{text}");
    assert_eq!(std::fs::read(&clash).unwrap(), before);
}

#[test]
fn a_run_into_the_photo_folder_warns_and_into_another_does_not() {
    let mut same = small_timelapse_app("warn_same_dir");
    same.output_dir = Some(same.input_dir.clone().unwrap());
    same.start_batch_stack();
    assert!(same.is_batch_running);
    assert!(
        toast_text(&same).contains("The stacked frames go into the folder of the photos. When you open it again, they count as photos."),
        "{}",
        toast_text(&same)
    );
    wait_for_batch(&mut same);

    let mut other = small_timelapse_app("warn_other_dir");
    other.start_batch_stack();
    assert!(other.is_batch_running);
    assert!(!toast_text(&other).contains("count as photos"), "{}", toast_text(&other));
    wait_for_batch(&mut other);
}

#[test]
fn a_single_image_never_asks() {
    let mut app = small_sequence_app("overwrite_single");
    for _ in 0..2 {
        app.start_batch_stack();
        assert!(app.is_batch_running && app.overwrite_dialog.is_none());
        wait_for_batch(&mut app);
    }
    assert_eq!(std::fs::read_dir(app.output_dir.as_ref().unwrap()).unwrap().count(), 2);
}

/// Runs one frame of `ui` with the given events, 50 ms after the previous one.
fn ui_frame(ctx: &egui::Context, t: &mut f64, events: Vec<egui::Event>, ui: impl FnMut(&egui::Context)) {
    *t += 0.05;
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0))),
        time: Some(*t),
        events,
        ..Default::default()
    };
    let _ = ctx.run(input, ui);
}

fn mouse(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }
}

fn esc(pressed: bool) -> egui::Event {
    egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed, repeat: false, modifiers: Default::default() }
}

#[test]
fn a_double_click_resets_a_slider_and_a_drag_still_moves_it() {
    let ctx = egui::Context::default();
    let (mut t, mut v, mut rect, mut changed) = (0.0, 40.0_f32, egui::Rect::NOTHING, false);
    let mut frame = |events: Vec<egui::Event>, v: &mut f32| {
        ui_frame(&ctx, &mut t, events, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let r = crate::ui::widgets::reset_slider(ui, v, -100.0..=100.0, 7.0);
                (rect, changed) = (r.rect, r.changed());
            });
        });
        (rect, changed)
    };
    let (r, _) = frame(vec![], &mut v);
    frame(vec![], &mut v);

    let at = r.left_center() + egui::vec2(r.width() * 0.25, 0.0);
    frame(vec![egui::Event::PointerMoved(at)], &mut v);
    frame(vec![mouse(at, true)], &mut v);
    assert!(v < 0.0, "a press moves the slider at once: {v}");
    let to = r.left_center() + egui::vec2(r.width() * 0.9, 0.0);
    frame(vec![egui::Event::PointerMoved(to)], &mut v);
    frame(vec![mouse(to, false)], &mut v);
    assert!(v > 50.0, "{v}");
    // Far enough in time from the drag.
    for _ in 0..20 {
        frame(vec![], &mut v);
    }

    frame(vec![egui::Event::PointerMoved(at)], &mut v);
    frame(vec![mouse(at, true)], &mut v);
    frame(vec![mouse(at, false)], &mut v);
    assert_ne!(v, 7.0, "one click is not a reset");
    frame(vec![mouse(at, true)], &mut v);
    let (_, changed) = frame(vec![mouse(at, false)], &mut v);
    assert!(v == 7.0 && changed, "{v}");
    frame(vec![], &mut v);
    assert_eq!(v, 7.0);
}

#[test]
fn esc_closes_one_dialog_at_a_time_and_only_with_the_safe_answer() {
    use crate::shortcuts::Dialog;
    let ctx = egui::Context::default();
    let (mut t, mut app) = (0.0, TlStackApp::new_for_test());
    app.show_about = true;
    app.show_settings = true;
    app.show_catalog_licence = true;
    let mask = SkyMask::full_sky(8, 8);
    app.sky_mask = Some(mask.clone());
    let mut found = mask;
    found.alpha.fill(0.5);
    app.found_mask = Some(AutoMask { mask: found, note: None });
    for next in [Some(Dialog::CatalogLicence), Some(Dialog::Settings), Some(Dialog::About), None] {
        ui_frame(&ctx, &mut t, vec![esc(true), esc(false)], |ctx| app.handle_keyboard_shortcuts(ctx));
        assert_eq!(app.top_dialog(), next);
    }
    assert!(app.sky_mask.as_ref().unwrap().alpha.iter().all(|a| *a == 1.0), "Esc keeps the user's mask");
}

#[test]
fn esc_in_a_text_field_or_an_open_list_keeps_the_window() {
    let ctx = egui::Context::default();
    let (mut t, mut app, mut text) = (0.0, TlStackApp::new_for_test(), String::new());
    app.show_settings = true;
    let id = egui::Id::new("field");
    let mut frame = |app: &mut TlStackApp, events: Vec<egui::Event>| {
        ui_frame(&ctx, &mut t, events, |ctx| {
            app.handle_keyboard_shortcuts(ctx);
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.add(egui::TextEdit::singleline(&mut text).id(id));
            });
        });
    };
    ctx.memory_mut(|m| m.request_focus(id));
    frame(&mut app, vec![]);
    frame(&mut app, vec![]);
    frame(&mut app, vec![esc(true), esc(false)]);
    assert!(app.show_settings, "the first Esc leaves the text field");
    ctx.memory_mut(|m| m.open_popup(id));
    frame(&mut app, vec![esc(true), esc(false)]);
    assert!(app.show_settings, "Esc closes an open list first");
    ctx.memory_mut(|m| m.close_popup());
    frame(&mut app, vec![esc(true), esc(false)]);
    assert!(!app.show_settings);
}

#[test]
fn reset_all_and_clear_all_can_be_undone_until_the_next_edit() {
    use crate::actions::sidecar::ResetKind::{Adjustments, Keyframes};
    let mut app = TlStackApp::new_for_test();
    app.input_frames = ["a.png", "b.png", "c.png"].iter().map(PathBuf::from).collect();
    app.frame_enabled = vec![true; 3];
    app.cfg.develop.exposure = 1.5;
    app.cfg.develop.contrast = 20.0;
    let edited = app.cfg.develop.clone();

    app.reset_develop();
    app.reset_develop();
    assert!(app.can_undo_reset(Adjustments) && !app.can_undo_reset(Keyframes));
    app.undo_reset();
    assert!(app.cfg.develop == edited && !app.can_undo_reset(Adjustments));

    // An edit after the reset withdraws the offer.
    app.reset_develop();
    app.cfg.develop.clarity = 5.0;
    assert!(!app.can_undo_reset(Adjustments));

    // Keyframes: undo brings them back, and with them the values of the current frame.
    app.cfg.develop = edited;
    app.set_keyframe_here();
    app.current_frame_idx = 2;
    app.cfg.develop.exposure = -1.0;
    app.set_keyframe_here();
    let keys = app.cfg.keyframes.keyframes.clone();
    app.clear_keyframes();
    app.current_frame_idx = 0;
    assert!(app.cfg.keyframes.keyframes.is_empty() && app.can_undo_reset(Keyframes));
    app.undo_reset();
    assert_eq!(app.cfg.keyframes.keyframes, keys);
    assert_eq!(app.cfg.develop.exposure, 1.5);

    // With keyframes, scrubbing changes the shown values but is not an edit.
    app.reset_develop();
    assert_eq!(app.cfg.develop.contrast, 0.0);
    app.current_frame_idx = 2;
    app.sync_develop_to_frame();
    assert!(app.can_undo_reset(Adjustments));
    // Another folder: nothing of the old one comes back.
    app.input_dir = Some(PathBuf::from("other"));
    assert!(!app.can_undo_reset(Adjustments));
    // Coming back later, or starting over, does not revive it.
    let dir = temp_frames_dir("reset_undo", &[]);
    for start_over in [false, true] {
        let mut app = TlStackApp::new_for_test();
        app.cfg.develop.contrast = 20.0;
        app.reset_develop();
        assert!(app.can_undo_reset(Adjustments));
        if start_over {
            app.new_session();
        } else {
            app.load_sidecar_for(&dir, true);
        }
        assert!(app.reset_undo.is_none());
    }
}

#[test]
fn auto_stretch_sets_fixed_values_from_the_stack() {
    let mut app = TlStackApp::new_for_test();
    app.cfg.develop.enabled = true;
    let neutral = app.cfg.develop.clone();
    app.auto_stretch();
    assert_eq!(app.cfg.develop, neutral, "without a stack nothing happens");

    // Dark ground below the horizon must not count as sky, also when the output is turned.
    let mut img = starry_image();
    let ground = 160 * img.width as usize * 3;
    img.data[ground..].fill(0);
    app.stacked_preview = Some(img.clone());
    app.auto_stretch();
    assert!(app.cfg.develop.sky_level < 1e-4 && app.toasts.visible()[0].text.contains("sky mask"), "the user hears that a mask is missing");
    app.cfg.orientation = quarter_turn();
    app.sky_mask = Some(SkyMask::from_horizon_line(img.width, img.height, 160.0, 160.0, 0.0));
    app.auto_stretch();
    let set = app.cfg.develop.clone();
    assert!((0.03..0.06).contains(&set.sky_level), "{}", set.sky_level);
    assert!(set.sky_black == 50.0 && set.stretch > 0.0);
    assert_eq!(app.build_effective_config().develop, set, "the export gets these numbers");

    // No sky at all: a message, and the values stay.
    app.sky_mask = Some(SkyMask { width: 2, height: 2, alpha: vec![0.0; 4] });
    app.auto_stretch();
    assert_eq!(app.cfg.develop, set);
}

#[test]
fn the_sky_level_follows_dehaze_and_belongs_to_one_folder() {
    let mut app = TlStackApp::new_for_test();
    app.cfg.develop.enabled = true;
    app.stacked_preview = Some(starry_image());
    app.auto_stretch();
    let measured = app.cfg.develop.clone();
    let set_dehaze = |app: &mut TlStackApp, v: f32| {
        let before = app.cfg.develop.clone();
        app.cfg.develop.dehaze = v;
        app.on_develop_edited(&before);
    };
    set_dehaze(&mut app, 80.0);
    assert!(app.cfg.develop.sky_level < measured.sky_level);
    assert_eq!(app.cfg.develop.stretch, measured.stretch);
    set_dehaze(&mut app, 0.0);
    assert_eq!(app.cfg.develop, measured);

    // Without a stack it waits for the next one.
    app.stacked_preview = None;
    set_dehaze(&mut app, 80.0);
    assert!(app.sky_level_stale && app.cfg.develop.sky_level == measured.sky_level);
    app.stacked_preview = Some(starry_image());
    app.update_sky_level();
    assert!(!app.sky_level_stale && app.cfg.develop.sky_level < measured.sky_level);

    let dir = temp_frames_dir("stretch_folder", &[]);
    app.load_sidecar_for(&dir, true);
    assert_eq!((app.cfg.develop.sky_level, app.cfg.develop.stretch), (0.0, measured.stretch));
}

#[test]
fn long_names_do_not_widen_the_sidebar() {
    use crate::panels::sidebar::Section;
    let ctx = egui::Context::default();
    crate::ui::icons::install_fonts(&ctx);
    let (mut t, mut app) = (0.0, TlStackApp::new_for_test());
    crate::ui::theme::install(&ctx, app.theme);
    let long = "a very long name that cannot fit into the panel ".repeat(4);
    app.add_layer(LayerKind::Brush);
    app.cfg.masks.layers[0].name = long.clone();
    app.input_dir = Some(PathBuf::from("frames"));
    app.input_frames = vec![PathBuf::from("frames/a.png")];
    app.frame_enabled = vec![true];
    app.output_dir = Some(PathBuf::from("out"));
    app.add_current_to_queue();
    app.batch_queue[0].label = long;
    for section in [Section::Develop, Section::Queue] {
        app.open_section = Some(section);
        for _ in 0..30 {
            ui_frame(&ctx, &mut t, vec![], |ctx| app.show_sidebar(ctx));
        }
        let state = egui::containers::panel::PanelState::load(&ctx, egui::Id::new("controls_panel")).unwrap();
        assert!(state.rect.width() <= 341.0, "{section:?}: {}", state.rect.width());
    }
}

#[test]
fn the_mask_toolbar_hides_while_a_dialog_is_open() {
    use crate::panels::sidebar::Section;
    let mut app = TlStackApp::new_for_test();
    app.open_section = Some(Section::Mask);
    app.cfg.stack.ground_mode = GroundMode::WindowStack;
    for dialog in [false, true] {
        let (ctx, mut t) = (egui::Context::default(), 0.0);
        app.show_catalog_offer = dialog;
        for _ in 0..3 {
            ui_frame(&ctx, &mut t, vec![], |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let rect = ui.max_rect();
                    app.show_mask_toolbar(ui, rect);
                });
            });
        }
        let shown = ctx.memory(|m| m.area_rect(egui::Id::new("mask_toolbar"))).is_some();
        assert_eq!(shown, !dialog);
    }
}

/// Draws the frames panel until its layout settles; returns its width.
fn draw_frames(ctx: &egui::Context, t: &mut f64, app: &mut TlStackApp) -> f32 {
    for _ in 0..12 {
        ui_frame(ctx, t, vec![], |ctx| app.show_frames_panel(ctx));
    }
    egui::containers::panel::PanelState::load(ctx, egui::Id::new("frames_panel")).unwrap().rect.width()
}

#[test]
fn frames_panel_keeps_its_width_and_shift_click_excludes_a_range() {
    let ctx = egui::Context::default();
    crate::ui::icons::install_fonts(&ctx);
    let (mut t, mut app) = (0.0, TlStackApp::new_for_test());
    crate::ui::theme::install(&ctx, app.theme);
    app.show_frames_panel = true;
    app.input_frames = (0..40).map(|i| PathBuf::from(format!("in/a_very_long_file_name_that_does_not_fit_{i:04}.NEF"))).collect();
    app.frame_enabled = vec![true; 40];
    app.current_frame_idx = 3;
    let width = draw_frames(&ctx, &mut t, &mut app);
    assert!(width <= 217.0, "{width}");
    app.frame_filter = "name".into();
    assert_eq!(draw_frames(&ctx, &mut t, &mut app), width);

    // The checkboxes start at the left edge of the panel; rows are 28 px apart.
    let panel = egui::containers::panel::PanelState::load(&ctx, egui::Id::new("frames_panel")).unwrap().rect;
    let shift = egui::Modifiers { shift: true, ..Default::default() };
    let click = |ctx: &egui::Context, t: &mut f64, app: &mut TlStackApp, y: f32, modifiers: egui::Modifiers| {
        let pos = egui::pos2(panel.left() + 22.0, y);
        for events in [
            vec![egui::Event::PointerMoved(pos)],
            vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers }],
            vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers }],
        ] {
            *t += 0.4;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0))),
                time: Some(*t),
                modifiers,
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| app.show_frames_panel(ctx));
        }
    };
    click(&ctx, &mut t, &mut app, 300.0, Default::default());
    click(&ctx, &mut t, &mut app, 300.0 + 4.0 * 28.0, shift);
    let off: Vec<usize> = (0..40).filter(|&i| !app.frame_enabled[i]).collect();
    assert_eq!(off.len(), 5, "{off:?}");
    assert_eq!(off[4] - off[0], 4);
}

/// Clicks the text `label` in what `ui` draws.
fn click_text(app: &mut TlStackApp, label: &str, mut ui: impl FnMut(&mut TlStackApp, &mut egui::Ui)) {
    let ctx = egui::Context::default();
    crate::ui::icons::install_fonts(&ctx);
    let mut time = 0.0;
    let mut frame = |events: Vec<egui::Event>| {
        time += 0.1;
        let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 1200.0)));
        let input = egui::RawInput { screen_rect, time: Some(time), events, ..Default::default() };
        ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |u| ui(app, u));
        })
    };
    frame(vec![]);
    let at = frame(vec![])
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == label => Some(t.pos + t.galley.size() / 2.0),
            _ => None,
        })
        .expect("the label is drawn");
    frame(vec![egui::Event::PointerMoved(at)]);
    frame(vec![mouse(at, true)]);
    frame(vec![mouse(at, false)]);
}

#[test]
fn a_new_ground_mode_redraws_the_preview() {
    let mut app = TlStackApp::new_for_test();
    // Stars on a dark sky, all of it masked as ground.
    let mut img = LinearImage::new_zeroed(160, 160);
    for (i, px) in img.data.as_chunks_mut::<3>().0.iter_mut().enumerate() {
        let (dx, dy) = ((i % 160 % 32) as f32 - 16.0, (i / 160 % 32) as f32 - 16.0);
        px.fill(3000 + (40000.0 * (-(dx * dx + dy * dy) / 8.0).exp()) as u16);
    }
    app.sky_mask = Some(SkyMask::empty(160, 160));
    app.stacked_preview = Some(img);
    app.cfg.astro.star_reduction_enabled = true;
    app.cfg.astro.star_reduction_strength = 1.0;
    app.cfg.develop.enabled = true;
    app.cfg.develop.clarity = 60.0;
    app.cfg.masks.enabled = true;
    app.add_layer(LayerKind::Sky);
    app.cfg.masks.layers[0].adjust.exposure = 1.0;
    let ctx = egui::Context::default();
    app.rebuild_textures_if_needed(&ctx);
    app.pending_preview_since = None;
    let shown = |app: &mut TlStackApp| {
        let source = app.stacked_preview.clone().unwrap();
        app.build_stacked_preview_rgb(&source, 4096, None).2
    };
    let masked = shown(&mut app);
    click_text(&mut app, "All sky", |app, ui| app.section_mask(ui));
    assert!(app.cfg.stack.ground_mode == GroundMode::AllSky);
    assert!(app.pending_preview_since.is_some(), "a refresh is due");
    let all_sky = shown(&mut app);
    assert!(all_sky != masked);
    // Nothing left in a cache from the other mode.
    app.stage_cache.clear();
    app.layer_planes = None;
    app.astro_mask_key = None;
    assert!(shown(&mut app) == all_sky);

    app.pending_preview_since = None;
    click_text(&mut app, "Ref only", |app, ui| app.section_mask(ui));
    assert!(app.pending_preview_since.is_some());
    assert!(shown(&mut app) == masked);
}

#[test]
fn a_new_input_gamma_reads_the_frame_again() {
    let waiting = |app: &TlStackApp| app.frame_loader_slot.0.lock().unwrap().pending.take().map(|p| (p.1, p.3));
    let open = |name: &str| {
        let mut app = TlStackApp::new_for_test();
        app.input_frames = vec!["a.tif".into(), name.into()];
        app.frame_enabled = vec![true; 2];
        app.current_frame_idx = 1;
        app.current_image = Some(flat_image(1));
        app.stacked_preview = Some(flat_image(2));
        app
    };
    let mut app = open("b.tif");
    click_text(&mut app, "Linear", |app, ui| app.section_sequence(ui));
    assert_eq!(waiting(&app), Some((1, InputColorSpace::Linear)));
    assert!(app.is_loading_frame && app.stacked_preview.is_none());

    // Reset brings sRGB back; a preset with the same gamma reads nothing.
    app.reset_settings_to_defaults();
    assert_eq!(waiting(&app), Some((1, InputColorSpace::Srgb)));
    app.reset_settings_to_defaults();
    assert_eq!(waiting(&app), None);

    // RAW and FITS files do not use this setting.
    for name in ["b.nef", "b.fits"] {
        let mut app = open(name);
        click_text(&mut app, "Linear", |app, ui| app.section_sequence(ui));
        assert_eq!(app.cfg.input_color, InputColorSpace::Linear);
        assert!(waiting(&app).is_none() && app.stacked_preview.is_some(), "{name}");
    }
}

#[test]
fn a_preview_with_the_old_input_gamma_is_not_shown() {
    for (name, shown) in [("a.tif", false), ("a.nef", true)] {
        let mut app = TlStackApp::new_for_test();
        app.input_frames = vec![name.into()];
        app.is_previewing = true;
        app.cfg.input_color = InputColorSpace::Linear;
        // Started while the setting was sRGB.
        send_star_preview(&mut app, 1000, None, None);
        assert!(!app.is_previewing);
        assert_eq!(app.stacked_preview.is_some(), shown, "{name}");
        assert_eq!(app.toasts.visible().iter().any(|t| t.text.contains("old input gamma")), !shown);
    }
}

#[test]
fn undo_keys_belong_to_the_layers_while_their_card_is_open() {
    use crate::panels::sidebar::Section;
    let ctx = egui::Context::default();
    let mut t = 0.0;
    let mut press = |app: &mut TlStackApp, key: egui::Key| {
        let event = |pressed| egui::Event::Key {
            key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::CTRL,
        };
        let input = egui::RawInput { modifiers: egui::Modifiers::CTRL, time: Some(t), events: vec![event(true), event(false)], ..Default::default() };
        t += 0.05;
        let _ = ctx.run(input, |ctx| app.handle_keyboard_shortcuts(ctx));
    };
    let mut app = TlStackApp::new_for_test();
    app.sky_mask = Some(SkyMask::full_sky(8, 8));
    app.fill_mask(false);
    let ground = |app: &TlStackApp| app.sky_mask.as_ref().unwrap().alpha[0] == 0.0;
    app.set_open_section(Some(Section::Develop));
    app.add_layer(LayerKind::Sky);
    assert!(app.tool == CanvasTool::Pan, "a sky layer has nothing to drag");
    press(&mut app, egui::Key::Z);
    assert!(app.cfg.masks.layers.is_empty() && ground(&app));
    press(&mut app, egui::Key::Z);
    assert!(ground(&app), "nothing left to undo here: the sky mask stays");
    press(&mut app, egui::Key::Y);
    assert_eq!(app.cfg.masks.layers.len(), 1);

    app.set_open_section(Some(Section::Mask));
    press(&mut app, egui::Key::Z);
    assert!(!ground(&app) && app.cfg.masks.layers.len() == 1);
}

fn quarter_turn() -> Orientation {
    Orientation::from_degrees_and_flips(90, false, false)
}

#[test]
fn the_preview_shows_the_crop_as_the_export_does() {
    let img = starry_image();
    let sensor = (img.width, img.height);
    for full_res in [false, true] {
        for limit in [4096, 100] {
            let mut app = TlStackApp::new_for_test();
            app.preview_full_res = full_res;
            app.stacked_preview_gen = 1;
            app.cfg.develop.enabled = true;
            app.cfg.develop.dehaze = 40.0;
            app.cfg.orientation = quarter_turn();
            let both = |app: &mut TlStackApp, wm: Option<&LoadedWatermark>| {
                let stacked = app.build_stacked_preview_rgb(&img, limit, wm);
                assert!(stacked == app.build_preview_rgb(StageId::DecodedProxy, 1, &img, limit, wm));
                stacked
            };
            let whole = both(&mut app, None);
            app.cfg.crop.rect = Some(CropRect { x: 0.25, y: 0.1, w: 0.5, h: 0.6 });
            let turned = app.cfg.orientation.output_dimensions(sensor.0, sensor.1);
            let part = app.cfg.crop.pixels(sensor, app.cfg.orientation).unwrap().scaled(turned, (whole.0, whole.1));
            let cropped = both(&mut app, None);
            assert_eq!((cropped.0, cropped.1), (part.w, part.h));
            assert!(cropped.2 == part.cut_rgb8(&whole.2, whole.0), "full_res {full_res}, limit {limit}");

            // The watermark goes on the cropped picture. While the tool is open there is none, and
            // the whole frame is shown.
            app.cfg.watermark.enabled = true;
            app.cfg.watermark.opacity = 1.0;
            app.cfg.watermark.anchor = WatermarkAnchor::BottomRight;
            (app.cfg.watermark.offset_x_pct, app.cfg.watermark.offset_y_pct) = (0.0, 0.0);
            let wm = LoadedWatermark::from_rgba8(4, 4, vec![255; 64]);
            assert_eq!(both(&mut app, Some(&wm)).2.last(), Some(&255));
            app.crop_before = Some(Crop::default());
            assert!(both(&mut app, Some(&wm)) == whole);
        }
    }
}

const RIGHT_HALF: CropRect = CropRect { x: 0.5, y: 0.0, w: 0.5, h: 1.0 };

#[test]
fn a_brush_stroke_on_a_cropped_preview_lands_in_the_frame() {
    let mut app = canvas_app();
    app.cfg.crop.rect = Some(RIGHT_HALF);
    app.cfg.stack.ground_mode = GroundMode::ReferenceOnly;
    app.sky_mask = Some(SkyMask { width: 900, height: 600, alpha: vec![0.0; 900 * 600] });
    app.tool = CanvasTool::PaintSky;
    app.brush_radius_norm = 0.02;
    let move_to = |x| egui::Event::PointerMoved(egui::pos2(x, 300.0));
    let click = |x| [[move_to(x)], [button(x, 300.0, true)], [button(x, 300.0, false)]];
    // The middle of the picture, then a point beside it: that one counts as its left edge.
    let (a, b) = (click(450.0), click(100.0));
    drive_canvas(&mut app, &[&a[0], &a[1], &a[2], &b[0], &b[1], &b[2]]);
    let mask = app.sky_mask.as_ref().unwrap();
    assert!(mask.get(675, 300) > 0.5 && mask.get(452, 300) > 0.5);
    assert_eq!((mask.get(325, 300), mask.get(560, 300)), (0.0, 0.0));
}

#[test]
fn zoom_refers_to_the_cropped_picture() {
    let ctx = egui::Context::default();
    let mut app = canvas_app();
    app.last_viewport_size = egui::vec2(900.0, 900.0);
    assert_eq!(app.current_fit_img_scale(&ctx), Some(1.0));
    app.cfg.crop.rect = Some(RIGHT_HALF);
    assert_eq!(app.current_fit_img_scale(&ctx), Some(1.5));
    assert_eq!(app.shown_dimensions(), Some((450, 600)));
    app.crop_before = Some(Crop::default());
    assert_eq!(app.shown_dimensions(), Some((900, 600)));
}

const MIDDLE: CropRect = CropRect { x: 0.25, y: 0.25, w: 0.5, h: 0.5 };

#[test]
fn the_crop_is_dragged_on_the_canvas_without_a_redraw() {
    let mut app = canvas_app();
    app.cfg.crop.rect = Some(MIDDLE);
    app.cfg.stack.ground_mode = GroundMode::ReferenceOnly;
    app.sky_mask = Some(SkyMask { width: 900, height: 600, alpha: vec![0.0; 900 * 600] });
    app.open_crop_tool();
    app.tool = CanvasTool::PaintSky;
    let to = |x: f32, y: f32| egui::Event::PointerMoved(egui::pos2(x, y));
    // The right edge is at x = 675.
    let steps: [&[egui::Event]; 4] =
        [&[to(675.0, 300.0)], &[button(675.0, 300.0, true)], &[to(575.0, 320.0)], &[to(575.0, 320.0)]];
    drive_canvas(&mut app, &steps);
    let r = app.cfg.crop.rect.unwrap();
    // The canvas has a margin, so a point is a little more than a pixel of the photo.
    assert!((r.w - 350.0 / 900.0).abs() < 0.006 && r.x == 0.25 && (r.h - 0.5).abs() < 1e-5, "{r:?}");
    assert!(!app.textures_dirty && !app.mask_tex_dirty);
    assert_eq!(app.pan, egui::Vec2::ZERO);
    assert!(app.sky_mask.as_ref().unwrap().alpha.iter().all(|a| *a == 0.0));

    // Inside the crop the whole rectangle moves.
    let steps: [&[egui::Event]; 4] =
        [&[to(400.0, 300.0)], &[button(400.0, 300.0, true)], &[to(490.0, 300.0)], &[button(490.0, 300.0, false)]];
    drive_canvas(&mut app, &steps);
    let moved = app.cfg.crop.rect.unwrap();
    assert!((moved.x - r.x - 0.1).abs() < 0.006 && (moved.w - r.w).abs() < 1e-5, "{moved:?}");
}

#[test]
fn esc_restores_and_enter_keeps_the_crop() {
    let mut app = canvas_app();
    let press = |app: &mut TlStackApp, key| {
        let event = egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() };
        let input = egui::RawInput { events: vec![event], ..Default::default() };
        let _ = egui::Context::default().run(input, |ctx| app.handle_keyboard_shortcuts(ctx));
    };
    press(&mut app, egui::Key::C);
    assert!(app.crop_before.is_some() && app.open_section == Some(crate::panels::sidebar::Section::Develop));
    app.cfg.crop.rect = Some(MIDDLE);
    app.show_about = true;
    press(&mut app, egui::Key::Escape);
    assert!(!app.show_about && app.crop_before.is_some(), "Esc closes the window first");
    press(&mut app, egui::Key::Escape);
    assert_eq!((app.crop_before, app.cfg.crop), (None, Crop::default()));

    for key in [egui::Key::Enter, egui::Key::C] {
        app.cfg.crop = Crop::default();
        press(&mut app, egui::Key::C);
        app.cfg.crop.rect = Some(MIDDLE);
        press(&mut app, key);
        assert_eq!((app.crop_before, app.cfg.crop.rect), (None, Some(MIDDLE)));
    }
    // The whole frame is no crop.
    press(&mut app, egui::Key::C);
    app.cfg.crop.rect = Some(CropRect::FULL);
    press(&mut app, egui::Key::Enter);
    assert_eq!(app.cfg.crop.rect, None);
    // Without a photo there is nothing to crop.
    let mut empty = TlStackApp::new_for_test();
    press(&mut empty, egui::Key::C);
    assert!(empty.crop_before.is_none());
}

#[test]
fn the_crop_tool_closes_with_its_sequence() {
    let cropping = || {
        let mut app = canvas_app();
        app.cfg.crop.rect = Some(MIDDLE);
        app.open_crop_tool();
        assert!(app.crop_before.is_some());
        app
    };
    let mut app = cropping();
    app.load_input_dir(temp_frames_dir("crop_tool", &["a1.png"]));
    assert_eq!((app.crop_before, app.cfg.crop), (None, Crop::default()));
    let mut app = cropping();
    app.new_session();
    assert_eq!((app.crop_before, app.cfg.crop), (None, Crop::default()));
    let mut app = cropping();
    app.set_open_section(None);
    assert_eq!((app.crop_before, app.cfg.crop.rect), (None, Some(MIDDLE)));
}

#[test]
fn turning_the_picture_keeps_the_locked_crop() {
    let mut app = canvas_app();
    let sensor = (900, 600);
    app.open_crop_tool();
    app.set_crop_ratio(CropRatio::from_view(16, 9, app.cfg.orientation));
    let before = app.cfg.crop;
    assert_eq!(before.pixels(sensor, Orientation::IDENTITY), Some(PxRect { x: 0, y: 47, w: 900, h: 506 }));
    app.cfg.orientation.rotate_cw();
    assert_eq!(app.cfg.crop, before);
    let turned = before.pixels(sensor, app.cfg.orientation).unwrap();
    assert_eq!((turned.w, turned.h), (506, 900));
    assert!((before.ratio.view_value(sensor, app.cfg.orientation).unwrap() - 9.0 / 16.0).abs() < 1e-6);
    // A new ratio is fitted around the middle of the crop.
    app.cfg.crop.rect = Some(CropRect { x: 0.6, y: 0.0, w: 0.4, h: 1.0 });
    app.set_crop_ratio(CropRatio::from_view(1, 1, app.cfg.orientation));
    let square = app.cfg.crop.pixels(sensor, Orientation::IDENTITY).unwrap();
    assert_eq!((square.x, square.w, square.h), (300, 600, 600));
}

#[test]
fn a_layer_brush_does_not_paint_what_the_crop_hides() {
    let mut app = canvas_app();
    app.cfg.crop.rect = Some(RIGHT_HALF);
    app.open_section = Some(crate::panels::sidebar::Section::Develop);
    app.cfg.masks.enabled = true;
    app.add_layer(LayerKind::Brush);
    assert!(app.tool == CanvasTool::EditLayer);
    app.layer_brush_radius = 0.02;
    app.layer_brush_flow = 1.0;
    let move_to = |x| egui::Event::PointerMoved(egui::pos2(x, 300.0));
    // Beside the picture: its left edge is painted, nothing further left.
    drive_canvas(&mut app, &[&[move_to(100.0)], &[button(100.0, 300.0, true)], &[button(100.0, 300.0, false)]]);
    let planes = MaskPlanes::build(&app.cfg.masks, 900, 600, None);
    assert_eq!(planes.layer_alpha(0, 325.0 / 900.0, 0.5), 0.0);
    assert!(planes.layer_alpha(0, 452.0 / 900.0, 0.5) > 0.5);
}

/// A stack of 600 x 400 px with stars, and the light of a meteor that is not in it.
fn stack_and_meteor() -> (LinearImage, MeteorLight) {
    let mut stack = LinearImage::new_zeroed(600, 400);
    for (i, px) in stack.data.as_chunks_mut::<3>().0.iter_mut().enumerate() {
        let (dx, dy) = ((i % 600 % 60) as f32 - 30.0, (i / 600 % 60) as f32 - 30.0);
        px.fill(3000 + (i % 7) as u16 * 40 + (30000.0 * (-(dx * dx + dy * dy) / 6.0).exp()) as u16);
    }
    let mut with = stack.clone();
    for x in 150..350u32 {
        for y in 97..104u32 {
            with.set_rgb_f32(x, y, with.get_rgb_f32(x, y).map(|v| v + 0.3));
        }
    }
    let light = MeteorLight::between(&with, &stack);
    (stack, light)
}

fn send_meteor_preview(app: &mut TlStackApp, stack: LinearImage, light: Option<MeteorLight>, mask: Option<SkyMask>) {
    let result = PreviewResult {
        meteors: light.map(Arc::new),
        scan_mask: mask.map(|mask| Arc::new(ScanMask { mask: Some(Arc::new(mask)), note: Some("not sure".into()) })),
        reference_image: stack.clone(),
        stacked_image: stack,
        reference_stars: Vec::new(),
        avg_inliers: 0,
        avg_rms_px: 0.0,
        alignment_failures: 0,
        elapsed_secs: 0.0,
        passthrough: false,
        compute_backend_used: "CPU".to_string(),
        gpu_fallback_warning: None,
        star_color_refs: None,
        corrected_image: None,
        star_correction: None,
    };
    let (session_id, index, input_color) = (app.session_id, app.current_frame_idx, app.cfg.input_color);
    app.tx.send(WorkerMsg::PreviewDone { session_id, index, input_color, result: Ok(result) }).unwrap();
    app.poll_messages(&egui::Context::default());
}

/// An app with three frames that keeps meteors.
fn keeping_app() -> TlStackApp {
    let mut app = TlStackApp::new_for_test();
    app.input_frames = ["a.tif", "b.tif", "c.tif"].map(PathBuf::from).to_vec();
    app.frame_enabled = vec![true; 3];
    app.cfg.window_size = 3;
    app.cfg.keep_meteors = Some(MeteorSensitivity::Medium);
    app
}

#[test]
fn meteors_show_in_the_stacked_preview_at_any_size() {
    let mut app = keeping_app();
    let (stack, light) = stack_and_meteor();
    send_meteor_preview(&mut app, stack.clone(), Some(light), None);
    app.cfg.astro.star_reduction_strength = 1.0;
    app.cfg.develop.contrast = 20.0;
    app.cfg.develop.clarity = 40.0;
    for case in 0..32u32 {
        let on = |bit: u32| case >> bit & 1 == 1;
        app.preview_full_res = on(0);
        app.preview_res_limit = if on(1) { 350 } else { u32::MAX };
        app.cfg.orientation = if on(2) { quarter_turn() } else { Orientation::IDENTITY };
        app.cfg.astro.star_reduction_enabled = on(3);
        app.cfg.develop.enabled = on(4);
        let cap = if on(1) { 300 } else { 4096 };
        let mut draw = |keep: bool| {
            app.cfg.keep_meteors = keep.then_some(MeteorSensitivity::Medium);
            app.build_stacked_preview_rgb(&stack, cap, None)
        };
        let (w, h, plain) = draw(false);
        let (_, _, with) = draw(true);
        let at = |x: f32, y: f32| {
            let (nx, ny) = app_point(on(2), x / 600.0, y / 400.0);
            (((ny * h as f32) as u32 * w + (nx * w as f32) as u32) * 3) as usize
        };
        for x in [160.0, 250.0, 340.0] {
            let i = at(x, 100.5);
            assert!(with[i] > plain[i].saturating_add(40), "case {case}: {} instead of {}", with[i], plain[i]);
        }
        let i = at(250.0, 350.0);
        assert_eq!(with[i], plain[i], "case {case}: far from the meteor");
        assert!(draw(false).2 == plain, "case {case}: switched off again");
    }
}

fn app_point(turned: bool, x: f32, y: f32) -> (f32, f32) {
    if turned { quarter_turn().map_norm_point(x, y) } else { (x, y) }
}

#[test]
fn switching_keep_meteors_redraws_or_asks_for_a_new_preview() {
    let mut app = keeping_app();
    app.redraw_when_meteors_switch();
    assert!(!app.meteor_preview_outdated(), "there is no preview yet");
    let (stack, light) = stack_and_meteor();
    app.preview_keeps_pending = app.keep_meteors_in_use();
    send_meteor_preview(&mut app, stack.clone(), Some(light), None);
    app.redraw_when_meteors_switch();
    assert!(!app.meteor_preview_outdated());
    let switched = |app: &mut TlStackApp| {
        app.pending_preview_since = None;
        app.redraw_when_meteors_switch();
        app.pending_preview_since.is_some()
    };
    assert!(!switched(&mut app), "nothing changed");
    app.mode_choice = StackModeChoice::Mean;
    assert!(switched(&mut app) && app.shown_meteors().is_none());
    assert!(!app.meteor_preview_outdated(), "nothing is missing");
    app.mode_choice = StackModeChoice::KappaSigma;
    assert!(switched(&mut app) && app.shown_meteors().is_some());
    app.meteor_sensitivity = MeteorSensitivity::High;
    assert!(app.meteor_preview_outdated());

    // Made without the switch.
    app.preview_keeps_pending = None;
    send_meteor_preview(&mut app, stack, None, None);
    assert!(app.meteor_preview_outdated() && app.astro_preview_outdated().is_some_and(|(_, stack)| stack));
}

#[test]
fn a_found_scan_mask_belongs_to_its_frames() {
    let mut app = keeping_app();
    let frames = app.enabled_frames();
    app.scan_frames_pending = Some(app.scan_frames(&frames));
    send_meteor_preview(&mut app, flat_image(9), None, Some(SkyMask::empty(8, 4)));
    assert!(app.scan_mask_for(&app.enabled_frames()).is_some());
    assert!(toast_text(&app).contains("not sure"));
    app.frame_enabled[1] = false;
    assert!(app.scan_mask_for(&app.enabled_frames()).is_none(), "other frames");
    app.frame_enabled[1] = true;
    assert!(app.scan_mask_for(&app.enabled_frames()).is_some());
    // Later previews use it and find none themselves.
    send_meteor_preview(&mut app, flat_image(9), None, None);
    assert!(app.scan_mask_for(&app.enabled_frames()).is_some());
    app.input_frames = ["x.tif", "y.tif", "z.tif"].map(PathBuf::from).to_vec();
    assert!(app.scan_mask_for(&app.enabled_frames()).is_none(), "another folder");
}

#[test]
fn keep_meteors_reaches_the_run_the_preset_and_the_saved_state() {
    let mut app = keeping_app();
    app.meteor_sensitivity = MeteorSensitivity::Low;
    assert_eq!(app.build_effective_config().keep_meteors, Some(MeteorSensitivity::Low));
    let preset = app.to_stack_preset();
    assert!(preset.keep_meteors);
    let json = serde_json::to_string(&app.to_persisted_state()).unwrap();
    let mut restored = TlStackApp::new_for_test();
    restored.restore_persisted(serde_json::from_str(&json).unwrap());
    assert_eq!(restored.build_effective_config().keep_meteors, Some(MeteorSensitivity::Low));
    let mut other = TlStackApp::new_for_test();
    other.apply_stack_preset(&preset);
    assert!(!other.preset_is_modified());
    assert_eq!(other.keep_meteors_in_use(), Some(MeteorSensitivity::Low));
    other.reset_settings_to_defaults();
    assert_eq!(other.build_effective_config().keep_meteors, None);
}

#[test]
fn the_panel_offers_keep_meteors_where_it_works() {
    use crate::panels::sidebar::Section;
    let mut app = keeping_app();
    app.cfg.keep_meteors = None;
    let drawn = |app: &mut TlStackApp, text: &str| drawn_texts(app, |app, ui| app.section_align(ui)).iter().any(|t| t.contains(text));
    assert!(drawn(&mut app, "Keep meteors") && !drawn(&mut app, "Sensitivity"));
    assert!(!app.section_summary(Section::Align).contains("meteors"));
    app.cfg.keep_meteors = Some(MeteorSensitivity::Medium);
    assert!(drawn(&mut app, "Sensitivity"));
    assert!(app.section_summary(Section::Align).ends_with(" · meteors"));
    click_text(&mut app, "High", |app, ui| app.section_align(ui));
    assert_eq!(app.build_effective_config().keep_meteors, Some(MeteorSensitivity::High));

    app.mode_choice = StackModeChoice::Mean;
    assert!(drawn(&mut app, "Mean shows each meteor in several frames") && !drawn(&mut app, "Sensitivity"));
    assert!(!app.section_summary(Section::Align).contains("meteors"));
    app.mode_choice = StackModeChoice::Median;
    app.cfg.window_size = 2;
    assert!(drawn(&mut app, "at least 3 frames"));
    app.output_mode = OutputMode::SingleImage;
    assert!(!drawn(&mut app, "Keep meteors"));
}

/// All texts that `ui` draws.
fn drawn_texts(app: &mut TlStackApp, mut ui: impl FnMut(&mut TlStackApp, &mut egui::Ui)) -> Vec<String> {
    let ctx = egui::Context::default();
    crate::ui::icons::install_fonts(&ctx);
    let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 1200.0)));
    let input = egui::RawInput { screen_rect, ..Default::default() };
    let out = ctx.run(input, |ctx| {
        egui::CentralPanel::default().show(ctx, |u| ui(app, u));
    });
    let text = |s: &egui::epaint::ClippedShape| match &s.shape {
        egui::Shape::Text(t) => Some(t.galley.text().to_string()),
        _ => None,
    };
    out.shapes.iter().filter_map(text).collect()
}

#[test]
fn an_untouched_mask_lets_the_meteor_scan_find_the_sky() {
    let dir = std::env::temp_dir().join(format!("tlstack_gui_scan_mask_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let night = generate_synthetic_sequence(&SyntheticSceneConfig { width: 640, height: 400, num_frames: 5, ..Default::default() });
    let mut app = keeping_app();
    app.input_frames = (0..5).map(|i| dir.join(format!("f{i}.tif"))).collect();
    app.frame_enabled = vec![true; 5];
    app.current_frame_idx = 2;
    for (img, path) in night.frames.iter().zip(&app.input_frames) {
        save_image(img, path, OutputFormat::Tiff16, OutputGamma::Srgb, 0.0).unwrap();
    }
    app.current_image = Some(night.frames[2].clone());
    app.ensure_mask_initialized();
    app.request_preview_stack();
    let ctx = egui::Context::default();
    let start = Instant::now();
    while app.is_previewing {
        app.poll_messages(&ctx);
        assert!(start.elapsed() < Duration::from_secs(60), "the preview does not end");
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(app.stacked_preview.is_some());
    assert!(app.scan_mask_for(&app.enabled_frames()).is_some(), "the sky was searched");
}

#[test]
fn the_queue_says_when_the_mask_of_the_scan_is_unsure() {
    let mut app = small_timelapse_app("queue_scan_note");
    app.cfg.window_size = 3;
    app.cfg.keep_meteors = Some(MeteorSensitivity::Medium);
    let found = ScanMask { mask: Some(Arc::new(SkyMask::full_sky(64, 64))), note: Some("not sure".into()) };
    app.found_scan_mask = Some((app.scan_frames(&app.enabled_frames()), Arc::new(found)));
    app.add_current_to_queue();
    app.start_batch_queue();
    wait_for_batch(&mut app);
    assert!(toast_text(&app).contains("not sure"), "{}", toast_text(&app));
}

#[test]
fn without_auto_res_switched_off_meteors_are_marked_as_old() {
    let mut app = keeping_app();
    let (stack, light) = stack_and_meteor();
    app.preview_keeps_pending = app.keep_meteors_in_use();
    send_meteor_preview(&mut app, stack, Some(light), None);
    let ctx = egui::Context::default();
    app.auto_preview = false;
    app.refresh_when_due(&ctx);
    app.pending_preview_since = None;
    app.cfg.keep_meteors = None;
    app.refresh_when_due(&ctx);
    assert!(app.pending_preview_since.is_some());

    // Without a preview there is nothing to mark.
    app.cfg.keep_meteors = Some(MeteorSensitivity::Medium);
    app.refresh_when_due(&ctx);
    app.pending_preview_since = None;
    app.stacked_preview = None;
    app.preview_meteors = None;
    app.refresh_when_due(&ctx);
    assert!(app.pending_preview_since.is_none());
}

#[test]
fn a_preview_of_two_frames_says_that_it_shows_no_meteors() {
    let mut app = small_timelapse_app("two_frame_preview");
    app.cfg.window_size = 3;
    app.cfg.keep_meteors = Some(MeteorSensitivity::Medium);
    app.set_preview_count(2);
    let ctx = egui::Context::default();
    let preview = |app: &mut TlStackApp| {
        app.request_preview_stack();
        let start = Instant::now();
        while app.is_previewing {
            app.poll_messages(&ctx);
            assert!(start.elapsed() < Duration::from_secs(60), "the preview does not end");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.stacked_preview.is_some());
    };
    preview(&mut app);
    assert!(toast_text(&app).contains("Meteors show from 3 preview frames on"), "{}", toast_text(&app));
    assert!(!app.meteor_preview_outdated(), "this preview cannot show them");
    app.set_preview_count(3);
    assert!(app.meteor_preview_outdated());
    preview(&mut app);
    assert!(!app.meteor_preview_outdated());

    // Meteors that the settings leave out are not searched for either.
    app.cfg.window_size = 2;
    app.set_preview_count(3);
    app.found_scan_mask = None;
    preview(&mut app);
    assert!(app.found_scan_mask.is_none() && app.preview_meteors.is_none());
}
