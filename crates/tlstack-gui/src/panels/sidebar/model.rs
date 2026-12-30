//! Sidebar section model: which card is open, per-card summary and status, and mask-tool routing.

use crate::prelude::*;
use crate::ui::icons::ph;

/// One accordion card in the left panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Section {
    Sequence,
    Window,
    Align,
    Astro,
    Mask,
    Develop,
    Output,
    Queue,
}

impl Section {
    pub(crate) const ALL: [Section; 8] = [
        Section::Sequence,
        Section::Window,
        Section::Align,
        Section::Astro,
        Section::Mask,
        Section::Develop,
        Section::Output,
        Section::Queue,
    ];

    pub(crate) fn title(self) -> &'static str {
        match self {
            Section::Sequence => "Sequence & Calibration",
            Section::Window => "Sliding Window",
            Section::Align => "Star Alignment & Stacking",
            Section::Astro => "Astro Settings",
            Section::Mask => "Freeze Ground & Sky Mask",
            Section::Develop => "Photo Adjustments & Masks",
            Section::Output => "Output",
            Section::Queue => "Batch Queue",
        }
    }

    pub(crate) fn icon(self) -> &'static str {
        match self {
            Section::Sequence => ph::FOLDER_OPEN,
            Section::Window => ph::STACK,
            Section::Align => ph::STAR,
            Section::Astro => ph::SPARKLE,
            Section::Mask => ph::MOUNTAINS,
            Section::Develop => ph::SLIDERS_HORIZONTAL,
            Section::Output => ph::EXPORT,
            Section::Queue => ph::QUEUE,
        }
    }
}

/// Status dot on a closed card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Ok,
    Warn(&'static str),
    Neutral,
}

impl TlStackApp {
    /// One-line summary shown on a closed card.
    pub(crate) fn section_summary(&self, s: Section) -> String {
        match s {
            Section::Sequence => {
                if self.input_dir.is_none() {
                    return "No folder".into();
                }
                let darks = match self.dark_frames.len() {
                    0 => "no darks".to_string(),
                    n => format!("{n} darks"),
                };
                format!("{} frames · {darks}", self.enabled_frame_count())
            }
            Section::Window if self.output_mode == OutputMode::SingleImage => "Preview only".into(),
            Section::Window => {
                let n = self.cfg.window_size;
                let mode = if n > 1 && self.cfg.stride == n {
                    "Blocks".to_string()
                } else if self.cfg.stride <= 1 {
                    "Sliding".to_string()
                } else {
                    format!("stride {}", self.cfg.stride)
                };
                format!("N={n} · {mode}")
            }
            Section::Align => {
                let mode = match self.mode_choice {
                    StackModeChoice::KappaSigma => format!("Kappa-Sigma {:.1}", self.kappa),
                    StackModeChoice::Mean => "Mean".into(),
                    StackModeChoice::Median => "Median".into(),
                };
                if self.keep_meteors_in_use().is_some() { mode + " · meteors" } else { mode }
            }
            Section::Astro => {
                let a = &self.cfg.astro;
                let rc = self.rc_astro_in_use();
                let parts: Vec<&str> = [
                    (self.cfg.flicker.is_active(), "Anti-flicker"),
                    (a.star_saturation_enabled, "Saturation"),
                    (a.star_shape_enabled, "Shape"),
                    (a.star_reduction_enabled, "Reduction"),
                    (a.color_calibration_enabled, "Colour"),
                    (a.chroma_denoise_enabled, "Denoise"),
                    (rc.bxt_enabled, "BXT"),
                    (rc.nxt_enabled, "NXT"),
                ]
                .into_iter()
                .filter_map(|(on, name)| on.then_some(name))
                .collect();
                if parts.is_empty() {
                    "Off".into()
                } else {
                    parts.join(" · ")
                }
            }
            Section::Develop => {
                let keys = self.cfg.keyframes.keyframes.len();
                let mut parts: Vec<String> = Vec::new();
                if self.cfg.develop.is_active() {
                    parts.push("On".into());
                }
                let layers = self.cfg.masks.layers.len();
                if layers > 0 && self.cfg.masks.enabled {
                    parts.push(format!("{layers} masks"));
                }
                if keys > 0 {
                    parts.push(format!("{keys} keyframes"));
                }
                if self.cfg.keyframes.exif_compensation {
                    parts.push("Holy Grail".into());
                }
                if parts.is_empty() {
                    "Off".into()
                } else {
                    parts.join(" · ")
                }
            }
            Section::Mask => match self.cfg.stack.ground_mode {
                GroundMode::WindowStack => "Freeze + Stack".into(),
                GroundMode::ReferenceOnly => "Ref only".into(),
                GroundMode::AllSky => "All sky".into(),
            },
            Section::Output => {
                let format = match self.cfg.output_format {
                    OutputFormat::Tiff16 => "TIFF 16",
                    OutputFormat::Png16 => "PNG 16",
                    OutputFormat::Jpeg8 => "JPEG",
                    OutputFormat::Fits32 => "FITS 32",
                };
                if self.output_mode == OutputMode::SingleImage {
                    return format!("Single · {format}");
                }
                let mut parts: Vec<&str> = Vec::new();
                if self.cfg.write_sequence {
                    parts.push(format);
                }
                if self.enable_video {
                    parts.push(match self.video_codec {
                        VideoCodec::H264Mp4 => "H.264",
                        VideoCodec::Hevc10Mp4 => "HEVC",
                        VideoCodec::ProRes422Hq => "ProRes",
                    });
                }
                if self.enable_meteor_tiff {
                    parts.push("Meteors");
                }
                if parts.is_empty() {
                    "Nothing enabled".into()
                } else {
                    parts.join(" · ")
                }
            }
            Section::Queue => match self.batch_queue.len() {
                0 => "Empty".into(),
                1 => "1 folder".into(),
                n => format!("{n} folders"),
            },
        }
    }

    /// Status dot for a card (amber when something needs attention).
    pub(crate) fn section_status(&self, s: Section) -> Status {
        match s {
            Section::Sequence => {
                if self.input_dir.is_none() {
                    Status::Warn("No input folder")
                } else if self.output_dir.is_none() {
                    Status::Warn("No output folder")
                } else {
                    Status::Ok
                }
            }
            Section::Mask => {
                if self.cfg.stack.ground_mode != GroundMode::AllSky && self.mask_untouched {
                    Status::Warn("Sky mask not painted — whole frame treated as sky")
                } else {
                    Status::Ok
                }
            }
            Section::Output => {
                if !self.any_output_enabled() {
                    Status::Warn("No output enabled")
                } else {
                    Status::Ok
                }
            }
            Section::Queue => Status::Neutral,
            Section::Astro | Section::Develop => Status::Neutral,
            Section::Window | Section::Align => Status::Ok,
        }
    }

    /// Opens `s` (closing any other card). Leaving the Mask card returns the canvas tool to Pan.
    pub(crate) fn set_open_section(&mut self, s: Option<Section>) {
        if self.open_section == Some(Section::Mask) && s != Some(Section::Mask) {
            self.tool = CanvasTool::Pan;
        }
        // The layer tool belongs to the Photo Adjustments card in the same way.
        if s != Some(Section::Develop) && self.tool == CanvasTool::EditLayer {
            self.tool = CanvasTool::Pan;
        }
        // So does the crop tool; the crop itself stays.
        if s != Some(Section::Develop) {
            self.finish_crop();
        }
        self.open_section = s;
    }

    /// B / E / H / `[` `]` and the mask toolbar: open the Mask card, then pick `tool`.
    /// No-op in All Sky mode (there is nothing to paint).
    pub(crate) fn select_mask_tool(&mut self, tool: CanvasTool) {
        if self.cfg.stack.ground_mode == GroundMode::AllSky {
            return;
        }
        self.set_open_section(Some(Section::Mask));
        self.tool = tool;
    }

    /// Records that the sky mask now differs from the untouched all-sky default.
    pub(crate) fn mark_mask_edited(&mut self) {
        self.mask_untouched = false;
    }

    /// Mask ▸ Fill sky (`true`) / Clear (ground) (`false`).
    pub(crate) fn fill_mask(&mut self, sky: bool) {
        self.push_mask_undo();
        if let Some(m) = &mut self.sky_mask {
            m.alpha.fill(if sky { 1.0 } else { 0.0 });
            self.mask_tex_dirty = true;
            // All sky is the default mask: it still needs painting.
            self.mask_untouched = sky;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b_opens_mask_card_and_selects_brush() {
        let mut a = TlStackApp::new_for_test();
        a.set_open_section(Some(Section::Window));
        a.select_mask_tool(CanvasTool::PaintSky);
        assert_eq!(a.open_section, Some(Section::Mask));
        assert!(a.tool == CanvasTool::PaintSky);
    }

    #[test]
    fn leaving_mask_card_returns_to_pan() {
        let mut a = TlStackApp::new_for_test();
        a.select_mask_tool(CanvasTool::EraseGround);
        a.set_open_section(Some(Section::Output));
        assert!(a.tool == CanvasTool::Pan);
        a.select_mask_tool(CanvasTool::EraseGround);
        a.set_open_section(None);
        assert!(a.tool == CanvasTool::Pan);
    }

    #[test]
    fn mask_tools_inactive_in_all_sky() {
        let mut a = TlStackApp::new_for_test();
        a.cfg.stack.ground_mode = GroundMode::AllSky;
        a.set_open_section(Some(Section::Window));
        a.select_mask_tool(CanvasTool::PaintSky);
        assert_eq!(a.open_section, Some(Section::Window));
        assert!(a.tool == CanvasTool::Pan);
    }

    #[test]
    fn summaries_match_spec() {
        let a = TlStackApp::new_for_test();
        assert_eq!(a.section_summary(Section::Sequence), "No folder");
        assert_eq!(a.section_summary(Section::Queue), "Empty");
        assert_eq!(a.section_summary(Section::Window), format!("N={} · Sliding", a.cfg.window_size));
    }

    #[test]
    fn output_summary_and_status_follow_the_mode() {
        let mut a = TlStackApp::new_for_test();
        assert_eq!(Section::Output.title(), "Output");
        a.enable_video = true;
        let timelapse = a.section_summary(Section::Output);
        assert_eq!(timelapse, "TIFF 16 · H.264");
        a.output_mode = OutputMode::SingleImage;
        assert_eq!(a.section_summary(Section::Output), "Single · TIFF 16");
        a.output_mode = OutputMode::Timelapse;
        assert_eq!(a.section_summary(Section::Output), timelapse);

        a.enable_video = false;
        a.cfg.write_sequence = false;
        assert!(matches!(a.section_status(Section::Output), Status::Warn(_)));
        a.output_mode = OutputMode::SingleImage;
        assert_eq!(a.section_status(Section::Output), Status::Ok);
        assert_eq!(a.section_summary(Section::Output), "Single · TIFF 16");
    }

    #[test]
    fn window_summary_in_single_mode() {
        let mut a = TlStackApp::new_for_test();
        a.output_mode = OutputMode::SingleImage;
        assert_eq!(a.section_summary(Section::Window), "Preview only");
    }

    #[test]
    fn labels_follow_the_output_mode() {
        let mut a = TlStackApp::new_for_test();
        a.input_frames = (0..8).map(|i| PathBuf::from(format!("f{i}.tif"))).collect();
        a.frame_enabled = vec![true; 8];
        a.frame_enabled[5] = false;
        a.current_frame_idx = 5;
        a.cfg.window_size = 5;
        assert_eq!(a.run_button_text().0, "Start Stacking");
        assert_eq!(a.frames_footer(), ("N=5 stride=1 -> 3 output frame(s)".into(), false));
        a.cfg.write_sequence = false;
        a.enable_meteor_tiff = true;
        assert_eq!(a.run_button_text().0, "Start Meteor Scan");

        a.output_mode = OutputMode::SingleImage;
        assert_eq!(a.run_button_text(), ("Stack Single Image", "Combine all included frames into one image"));
        assert_eq!(a.single_image_info(), "7 frames · ref #5", "frame 6 is excluded, frame 5 is nearest");
        assert_eq!(a.frames_footer(), ("7 frames -> 1 image".into(), false));
        a.frame_enabled = vec![false; 8];
        assert_eq!(a.single_image_info(), "0 frames");
        a.frame_enabled[1] = true;
        assert_eq!(a.frames_footer(), ("Need at least 2 frames".into(), true));
    }

    /// Both modes with every output on fit the narrowest sidebar, and drawing them changes nothing.
    #[test]
    fn output_card_fits_the_narrowest_sidebar() {
        for mode in [OutputMode::Timelapse, OutputMode::SingleImage] {
            let mut a = TlStackApp::new_for_test();
            a.output_mode = mode;
            a.enable_video = true;
            a.video_resolution = VideoResolution::Custom { width: 3840, height: 2160 };
            a.enable_meteor_tiff = true;
            a.meteor_align_to_ref = true;
            a.cfg.watermark.enabled = true;
            a.input_frames = vec![PathBuf::from("a.tif"), PathBuf::from("b.tif")];
            a.frame_enabled = vec![true, true];
            a.current_image = Some(LinearImage::new_zeroed(600, 400));
            a.open_section = Some(Section::Output);
            let before = a.to_stack_preset();
            let ctx = egui::Context::default();
            crate::ui::icons::install_fonts(&ctx);
            crate::ui::theme::install(&ctx, crate::ui::theme::ThemeChoice::Dark);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0));
            let narrow = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 800.0));
            ctx.data_mut(|d| {
                d.insert_persisted(egui::Id::new("controls_panel"), egui::containers::panel::PanelState { rect: narrow })
            });
            let mut width = 0.0;
            for _ in 0..4 {
                let raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                let _ = ctx.run(raw, |ctx| {
                    a.show_sidebar(ctx);
                    width = ctx.used_rect().width();
                });
            }
            assert!(width <= 301.0, "{mode:?}: sidebar grew to {width}");
            assert_eq!(a.to_stack_preset(), before);
        }
    }

    #[test]
    fn drawing_the_window_card_keeps_one_frame_per_stack() {
        let mut a = TlStackApp::new_for_test();
        a.cfg.window_size = 1;
        a.open_section = Some(Section::Window);
        let ctx = egui::Context::default();
        crate::ui::icons::install_fonts(&ctx);
        crate::ui::theme::install(&ctx, crate::ui::theme::ThemeChoice::Dark);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0));
        for _ in 0..4 {
            let raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            let _ = ctx.run(raw, |ctx| a.show_sidebar(ctx));
        }
        assert_eq!(a.cfg.window_size, 1);
    }

    #[test]
    fn develop_card_sits_sixth_and_summarises_its_state() {
        assert_eq!(Section::ALL[5], Section::Develop);
        assert_eq!(Section::Develop.title(), "Photo Adjustments & Masks");
        let mut a = TlStackApp::new_for_test();
        assert_eq!(a.section_summary(Section::Develop), "Off");
        a.cfg.develop.enabled = true;
        assert_eq!(a.section_summary(Section::Develop), "Off", "enabled but neutral changes nothing");
        a.cfg.develop.exposure = 0.5;
        a.cfg.keyframes.exif_compensation = true;
        a.cfg.keyframes.set(Keyframe { frame: "a.tif".into(), ..Default::default() });
        assert_eq!(a.section_summary(Section::Develop), "On · 1 keyframes · Holy Grail");
        a.add_layer(LayerKind::Sky);
        a.add_layer(LayerKind::Radial);
        assert_eq!(a.section_summary(Section::Develop), "On · 2 masks · 1 keyframes · Holy Grail");
        a.cfg.masks.enabled = false;
        assert_eq!(a.section_summary(Section::Develop), "On · 1 keyframes · Holy Grail");
    }

    #[test]
    fn layer_tool_follows_the_selected_layer_and_the_open_card() {
        let mut a = TlStackApp::new_for_test();
        a.set_open_section(Some(Section::Develop));
        a.add_layer(LayerKind::Radial);
        assert!(a.tool == CanvasTool::EditLayer && a.selected_layer == Some(0));
        a.add_layer(LayerKind::Foreground);
        assert!(a.tool == CanvasTool::Pan, "sky and foreground layers have nothing to drag");
        a.add_layer(LayerKind::Brush);
        assert!(a.tool == CanvasTool::EditLayer && a.selected_layer == Some(2));
        // Leaving the card gives the canvas back to panning.
        a.set_open_section(Some(Section::Output));
        assert!(a.tool == CanvasTool::Pan);
        // Undo walks back through the three additions, redo forward again.
        a.set_open_section(Some(Section::Develop));
        a.select_layer(Some(2));
        assert!(a.tool == CanvasTool::EditLayer);
        // Undoing the brush layer selects the foreground layer: nothing to drag there.
        a.undo_layers();
        assert!(a.selected_layer == Some(1) && a.tool == CanvasTool::Pan);
        a.undo_layers();
        assert_eq!(a.cfg.masks.layers.len(), 1);
        a.redo_layers();
        assert_eq!(a.cfg.masks.layers.len(), 2);
        a.undo_layers();
        a.undo_layers();
        a.undo_layers();
        assert!(a.cfg.masks.layers.is_empty() && a.selected_layer.is_none());
    }

    #[test]
    fn astro_card_sits_fourth_and_summarises_enabled_options() {
        assert_eq!(Section::ALL[3], Section::Astro);
        let mut a = TlStackApp::new_for_test();
        assert_eq!(a.section_summary(Section::Astro), "Off");
        a.cfg.flicker.enabled = true;
        a.cfg.astro.star_reduction_enabled = true;
        a.cfg.astro.chroma_denoise_enabled = true;
        assert_eq!(a.section_summary(Section::Astro), "Anti-flicker · Reduction · Denoise");
    }

    /// Lays out every card headlessly with all Faz 2 options switched on.
    #[test]
    fn every_card_lays_out_with_faz2_options_enabled() {
        let mut a = TlStackApp::new_for_test();
        a.input_dir = Some(PathBuf::from("frames"));
        a.current_image = Some(LinearImage::new_zeroed(600, 400));
        a.sequence_meta = Some(FrameMeta {
            make: Some("NIKON CORPORATION".into()),
            model: Some("NIKON D5300".into()),
            focal_length_mm: Some(18.0),
            exposure_time_s: Some(20.0),
            iso: Some(3200),
            f_number: Some(3.5),
            ..Default::default()
        });
        assert_eq!(
            TlStackApp::metadata_summary(a.sequence_meta.as_ref().unwrap()),
            "NIKON D5300 · 18 mm · f/3.5 · 20 s · ISO 3200"
        );
        a.cfg.flicker.enabled = true;
        a.cfg.passthrough.enabled = true;
        a.cfg.astro.star_saturation_enabled = true;
        a.cfg.astro.star_reduction_enabled = true;
        a.cfg.astro.color_calibration_enabled = true;
        a.cfg.astro.chroma_denoise_enabled = true;
        a.input_frames = vec![PathBuf::from("frames/a.tif"), PathBuf::from("frames/b.tif")];
        a.frame_enabled = vec![true, true];
        a.cfg.develop.enabled = true;
        a.cfg.develop.contrast = 20.0;
        a.cfg.develop.curves.red = CurvePoints(vec![[0.0, 0.0], [0.5, 0.6], [1.0, 1.0]]);
        let captured = Keyframe::capture("a.tif", &a.cfg.develop);
        a.cfg.keyframes.set(captured);
        a.cfg.astro.star_shape_enabled = true;
        // One layer of every kind, each selected in turn below.
        for kind in [LayerKind::Radial, LayerKind::Brush, LayerKind::Sky, LayerKind::Foreground] {
            a.add_layer(kind);
        }
        a.cfg.masks.layers[0].adjust.exposure = 0.5;
        let masks_before = a.cfg.masks.clone();
        let develop_before = a.cfg.develop.clone();

        let ctx = egui::Context::default();
        crate::ui::icons::install_fonts(&ctx);
        for s in Section::ALL {
            a.open_section = Some(s);
            let _ = ctx.run(egui::RawInput::default(), |ctx| a.show_sidebar(ctx));
        }
        // Laying a card out must not change any setting.
        assert!(a.cfg.astro.star_reduction_enabled && a.cfg.flicker.enabled);
        assert_eq!(a.optics_override, OpticsOverride::default());
        assert_eq!(a.cfg.develop, develop_before);
        assert_eq!(a.cfg.keyframes.keyframes.len(), 1);
        // The layer editor of every mask type lays out too, and drawing it changes nothing.
        for idx in 0..4 {
            a.selected_layer = Some(idx);
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| a.mask_layers_block(ui));
            });
        }
        assert_eq!(a.cfg.masks, masks_before);
    }

    #[test]
    fn window_summary_shows_custom_stride() {
        let mut a = TlStackApp::new_for_test();
        a.cfg.window_size = 5;
        a.cfg.stride = 3;
        assert_eq!(a.section_summary(Section::Window), "N=5 · stride 3");
    }

    #[test]
    fn undo_without_mask_keeps_untouched() {
        let mut a = TlStackApp::new_for_test();
        a.push_mask_undo();
        assert!(a.mask_untouched);
    }

    #[test]
    fn fill_sky_counts_as_untouched_clear_as_edited() {
        let mut a = TlStackApp::new_for_test();
        a.sky_mask = Some(SkyMask::full_sky(8, 8));
        a.fill_mask(false);
        assert!(!a.mask_untouched);
        a.fill_mask(true);
        assert!(a.mask_untouched);
        a.undo_mask();
        assert!(!a.mask_untouched);
    }

    #[test]
    fn sequence_warns_without_input() {
        let a = TlStackApp::new_for_test();
        assert!(matches!(a.section_status(Section::Sequence), Status::Warn(_)));
    }

    #[test]
    fn mask_warns_when_untouched_in_freeze_mode() {
        let a = TlStackApp::new_for_test(); // default mode Freeze+Stack, mask_untouched = true
        assert!(matches!(a.section_status(Section::Mask), Status::Warn(_)));
    }

    #[test]
    fn mask_ok_after_edit() {
        let mut a = TlStackApp::new_for_test();
        a.mark_mask_edited();
        assert!(matches!(a.section_status(Section::Mask), Status::Ok));
    }

    #[test]
    fn undo_restores_untouched_flag() {
        let mut a = TlStackApp::new_for_test();
        a.sky_mask = Some(SkyMask::full_sky(8, 8));
        a.push_mask_undo();
        assert!(!a.mask_untouched);
        a.undo_mask();
        assert!(a.mask_untouched);
    }

    #[test]
    fn recent_missing_uses_cache_not_filesystem() {
        let a = TlStackApp::new_for_test();
        let ghost = PathBuf::from("Z:/definitely/not/here");
        a.recent_status.lock().unwrap().insert(ghost.clone(), false);
        assert!(!a.recent_is_missing(&ghost));
    }

    #[test]
    fn toggling_watermark_does_not_shift_sidebar_width() {
        let mut a = TlStackApp::new_for_test();
        a.open_section = Some(Section::Output);
        let ctx = egui::Context::default();
        crate::ui::icons::install_fonts(&ctx);
        crate::ui::theme::install(&ctx, crate::ui::theme::ThemeChoice::Dark);

        let raw = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            ..Default::default()
        };
        let run_frame = |app: &mut TlStackApp| -> f32 {
            let mut width = 0.0;
            let _ = ctx.run(raw(), |ctx| {
                app.show_sidebar(ctx);
                width = ctx.used_rect().width();
            });
            width
        };

        // The first frame with the watermark on leaves its header open for the rest of the test.
        a.cfg.watermark.enabled = true;
        run_frame(&mut a);
        a.cfg.watermark.enabled = false;
        let mut base_w = 0.0;
        for _ in 0..3 {
            base_w = run_frame(&mut a);
        }

        a.cfg.watermark.enabled = true;
        let first_wm_w = run_frame(&mut a);
        let mut last_wm_w = first_wm_w;
        for _ in 0..4 {
            last_wm_w = run_frame(&mut a);
        }

        assert!(
            (first_wm_w - base_w).abs() < 0.5 && (last_wm_w - base_w).abs() < 0.5,
            "sidebar width shifted when watermark was enabled: base={base_w}, frame1={first_wm_w}, frame5={last_wm_w}"
        );
    }
}
