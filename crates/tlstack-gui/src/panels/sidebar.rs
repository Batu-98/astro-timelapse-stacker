use crate::prelude::*;

impl TlStackApp {
    pub(crate) fn show_sidebar(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("controls_panel")
            .default_width(315.0)
            .resizable(true)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.heading("Timelapse Stacker");
                    ui.label(
                        egui::RichText::new("Lightweight Night-Sky Sliding-Window Stacker")
                            .small()
                            .weak(),
                    );
                    ui.add_space(4.0);

                    // Presets Bar (Built-in + TOML Load/Save + Reset)
                    ui.horizontal_wrapped(|ui| {
                        let presets = StackPreset::builtin_presets();
                        let mut picked: Option<StackPreset> = None;
                        egui::ComboBox::from_id_salt("preset_combo")
                            .selected_text(&self.selected_preset_name)
                            .width(126.0)
                            .show_ui(ui, |ui| {
                                for p in &presets {
                                    let selected = self.selected_preset_name == p.name;
                                    if ui.selectable_label(selected, &p.name).clicked() {
                                        picked = Some(p.clone());
                                    }
                                }
                            });
                        if let Some(p) = picked {
                            self.apply_stack_preset(&p);
                            self.status_line = format!("Applied preset: {}", p.name);
                        }
                        if ui
                            .small_button("Load")
                            .on_hover_text("Load stacking settings from a .toml preset file")
                            .clicked()
                        {
                            if let Some(path) = rfd::FileDialog::new()
                                .add_filter("TOML Preset", &["toml"])
                                .pick_file()
                            {
                                match StackPreset::load_from_file(&path) {
                                    Ok(p) => {
                                        self.apply_stack_preset(&p);
                                        self.status_line = format!(
                                            "Loaded preset '{}' from {}",
                                            self.selected_preset_name,
                                            path.display()
                                        );
                                    }
                                    Err(e) => {
                                        self.status_line = format!("Failed loading preset: {e}");
                                    }
                                }
                            }
                        }
                        if ui
                            .small_button("Save")
                            .on_hover_text("Save current stacking settings to a .toml preset file")
                            .clicked()
                        {
                            if let Some(path) = rfd::FileDialog::new()
                                .add_filter("TOML Preset", &["toml"])
                                .set_file_name("tlstack_preset.toml")
                                .save_file()
                            {
                                match self.to_stack_preset().save_to_file(&path) {
                                    Ok(()) => {
                                        self.status_line =
                                            format!("Saved preset to {}", path.display());
                                    }
                                    Err(e) => {
                                        self.status_line = format!("Failed saving preset: {e}");
                                    }
                                }
                            }
                        }
                        if ui
                            .add_enabled(
                                !self.is_batch_running,
                                egui::Button::new("Reset").small(),
                            )
                            .on_hover_text("Reset all stacking & preview settings back to defaults")
                            .clicked()
                        {
                            self.reset_settings_to_defaults();
                        }
                    });
                    ui.add_space(6.0);

                    // 1. Files & Calibration
                    egui::CollapsingHeader::new("1. Sequence & Calibration")
                        .default_open(true)
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                if ui
                                    .add_enabled(
                                        !self.is_batch_running,
                                        egui::Button::new("Select Input Folder..."),
                                    )
                                    .on_hover_text("Open a folder of RAW (.NEF/.CR2/.ARW/.DNG), TIFF, PNG, or JPEG frames")
                                    .clicked()
                                {
                                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                        self.load_input_dir(dir);
                                    }
                                }
                                if ui
                                    .add_enabled(
                                        !self.is_batch_running,
                                        egui::Button::new("Generate Demo"),
                                    )
                                    .on_hover_text("Generate a 9-frame synthetic starfield + horizon demo sequence")
                                    .clicked()
                                {
                                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                        self.start_generate_demo(dir.join("tlstack_demo"));
                                    }
                                }
                                if self.input_dir.is_none() {
                                    if let Some(prev) = self.last_input_dir.clone() {
                                        if prev.is_dir()
                                            && ui
                                                .small_button("Reopen Last")
                                                .on_hover_text(prev.display().to_string())
                                                .clicked()
                                        {
                                            self.load_input_dir(prev);
                                        }
                                    }
                                }
                            });
                            if let Some(dir) = self.input_dir.clone() {
                                ui.horizontal(|ui| {
                                    let active = self.enabled_frame_count();
                                    let total = self.input_frames.len();
                                    let count_str = if active == total {
                                        format!("{total} frames")
                                    } else {
                                        format!("{active}/{total} active")
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(format!(
                                                "{} ({count_str})",
                                                short_path_display(&dir)
                                            ))
                                            .small()
                                            .color(egui::Color32::LIGHT_BLUE),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(dir.display().to_string());
                                    if ui
                                        .small_button("Open")
                                        .on_hover_text("Reveal input folder in file explorer")
                                        .clicked()
                                    {
                                        if let Err(e) = open_in_file_manager(&dir) {
                                            self.status_line = e;
                                        }
                                    }
                                });
                            }

                            ui.horizontal(|ui| {
                                if ui
                                    .add_enabled(
                                        !self.is_batch_running,
                                        egui::Button::new("Output Folder..."),
                                    )
                                    .on_hover_text("Choose destination folder for stacked images & video")
                                    .clicked()
                                {
                                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                        self.output_dir = Some(dir);
                                        self.output_dir_is_auto = false;
                                    }
                                }
                                if let Some(out) = self.output_dir.clone() {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(short_path_display(&out))
                                                .small()
                                                .weak(),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(out.display().to_string());
                                    if ui
                                        .small_button("Open")
                                        .on_hover_text("Open output folder in file explorer")
                                        .clicked()
                                    {
                                        if let Err(e) = open_in_file_manager(&out) {
                                            self.status_line = e;
                                        }
                                    }
                                }
                            });

                            ui.horizontal(|ui| {
                                if ui.button("Darks...").clicked() {
                                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                        match discover_frames_in_dir(&dir) {
                                            Ok(fs) if !fs.is_empty() => {
                                                self.status_line = format!(
                                                    "Loaded {} dark frame(s) from {}",
                                                    fs.len(),
                                                    dir.display()
                                                );
                                                self.dark_frames = fs;
                                                self.dark_dir = Some(dir);
                                                self.cached_dark_key = None;
                                                self.cached_master_dark = None;
                                            }
                                            Ok(_) => {
                                                self.status_line = format!(
                                                    "No supported dark frames found in {}",
                                                    dir.display()
                                                );
                                            }
                                            Err(e) => {
                                                self.status_line =
                                                    format!("Error reading darks folder: {e}");
                                            }
                                        }
                                    }
                                }
                                ui.label(egui::RichText::new(format!("{} darks", self.dark_frames.len())).small());
                                if !self.dark_frames.is_empty() && ui.small_button("x").clicked() {
                                    self.dark_frames.clear();
                                    self.dark_dir = None;
                                    self.cached_dark_key = None;
                                    self.cached_master_dark = None;
                                }
                            });

                            ui.horizontal(|ui| {
                                if ui.button("Flats...").clicked() {
                                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                        match discover_frames_in_dir(&dir) {
                                            Ok(fs) if !fs.is_empty() => {
                                                self.status_line = format!(
                                                    "Loaded {} flat frame(s) from {}",
                                                    fs.len(),
                                                    dir.display()
                                                );
                                                self.flat_frames = fs;
                                                self.flat_dir = Some(dir);
                                                self.cached_flat_key = None;
                                                self.cached_master_flat = None;
                                            }
                                            Ok(_) => {
                                                self.status_line = format!(
                                                    "No supported flat frames found in {}",
                                                    dir.display()
                                                );
                                            }
                                            Err(e) => {
                                                self.status_line =
                                                    format!("Error reading flats folder: {e}");
                                            }
                                        }
                                    }
                                }
                                ui.label(egui::RichText::new(format!("{} flats", self.flat_frames.len())).small());
                                if !self.flat_frames.is_empty() && ui.small_button("x").clicked() {
                                    self.flat_frames.clear();
                                    self.flat_dir = None;
                                    self.cached_flat_key = None;
                                    self.cached_master_flat = None;
                                }
                            });

                            ui.horizontal(|ui| {
                                ui.checkbox(&mut self.enable_hot_pixel, "Hot-Pixel Removal")
                                    .on_hover_text("Remove isolated bright sensor hot pixels before demosaicing using a Bayer-aware median filter");
                                if self.enable_hot_pixel {
                                    ui.add(
                                        egui::DragValue::new(&mut self.hot_pixel_sigma)
                                            .speed(0.1)
                                            .range(2.5..=12.0)
                                            .prefix("σ="),
                                    )
                                    .on_hover_text("Detection threshold in local MAD sigmas (lower = more aggressive)");
                                }
                            });
                        });

                    // 2. Sliding Window
                    egui::CollapsingHeader::new("2. Sliding Window")
                        .default_open(true)
                        .show(ui, |ui| {
                            ui.add(
                                egui::Slider::new(&mut self.cfg.window_size, 2..=15)
                                    .text("Frames / Stack (N)"),
                            )
                            .on_hover_text("Number of consecutive frames combined into each output frame (higher = lower noise)");
                            let max_stride = self.cfg.window_size.max(1);
                            if self.cfg.stride > max_stride {
                                self.cfg.stride = max_stride;
                            }
                            ui.add(
                                egui::Slider::new(&mut self.cfg.stride, 1..=max_stride)
                                    .text("Stride (Step)"),
                            )
                            .on_hover_text("Step size between consecutive windows: 1 = smooth sliding window, N = non-overlapping blocks");
                            ui.horizontal(|ui| {
                                if ui
                                    .small_button("Sliding (1)")
                                    .on_hover_text("Slide by 1 frame per output (preserves smooth timelapse motion)")
                                    .clicked()
                                {
                                    self.cfg.stride = 1;
                                }
                                if ui
                                    .small_button("Disjoint Blocks (N)")
                                    .on_hover_text("Group every N frames into 1 output frame (shorter timelapse)")
                                    .clicked()
                                {
                                    self.cfg.stride = self.cfg.window_size;
                                }
                            });

                            ui.horizontal(|ui| {
                                ui.label("Edges:");
                                ui.radio_value(
                                    &mut self.cfg.edge_handling,
                                    EdgeHandling::FullWindowsOnly,
                                    "Full Only",
                                )
                                .on_hover_text("Only output windows with full N frames (uniform noise level)");
                                ui.radio_value(
                                    &mut self.cfg.edge_handling,
                                    EdgeHandling::KeepFrameCount,
                                    "Keep Count",
                                )
                                .on_hover_text("Shrink windows at the start/end so output frame count matches input");
                            });

                            let active_cnt = self.enabled_frame_count();
                            if active_cnt > 0 {
                                match plan_windows(
                                    active_cnt,
                                    self.cfg.window_size,
                                    self.cfg.stride,
                                    self.cfg.edge_handling,
                                ) {
                                    Ok(w) => {
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "Output: {} frames (noise ~{:.2}x lower)",
                                                w.len(),
                                                (self.cfg.window_size as f32).sqrt()
                                            ))
                                            .small()
                                            .color(egui::Color32::from_rgb(120, 220, 160)),
                                        );
                                    }
                                    Err(_) => {
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "Need at least {} active frames (currently {})",
                                                self.cfg.window_size, active_cnt
                                            ))
                                            .small()
                                            .color(egui::Color32::from_rgb(250, 180, 90)),
                                        );
                                    }
                                }
                            }
                        });

                    // 3. Alignment & Stacking
                    egui::CollapsingHeader::new("3. Star Alignment & Stacking")
                        .default_open(true)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.radio_value(
                                    &mut self.mode_choice,
                                    StackModeChoice::KappaSigma,
                                    "Kappa-Sigma",
                                )
                                .on_hover_text("Rejects satellite/airplane trails & outliers while preserving full SNR");
                                ui.radio_value(&mut self.mode_choice, StackModeChoice::Mean, "Mean")
                                    .on_hover_text("Fast simple average (no trail rejection)");
                                ui.radio_value(
                                    &mut self.mode_choice,
                                    StackModeChoice::Median,
                                    "Median",
                                )
                                .on_hover_text("Strong outlier rejection, slightly less noise reduction than Kappa-Sigma");
                            });
                            if self.mode_choice == StackModeChoice::KappaSigma {
                                ui.add(
                                    egui::Slider::new(&mut self.kappa, 1.5..=4.0)
                                        .text("Sigma Kappa"),
                                )
                                .on_hover_text("Outlier clipping threshold (2.0–2.5 recommended for removing satellites/airplanes)");
                                if self.cfg.window_size == 2 {
                                    ui.checkbox(
                                        &mut self.cfg.stack.bright_outlier_guard_n2,
                                        "N=2 Bright Streak Guard",
                                    )
                                    .on_hover_text("Suppresses sudden bright streaks (satellites/planes) even when stacking only 2 frames");
                                }
                            }
                            ui.checkbox(
                                &mut self.cfg.align.enable_local_mesh,
                                "Wide-Angle Local Mesh Compensation",
                            )
                            .on_hover_text("Corrects residual wide-angle lens distortion (14–24mm) across image corners");
                            ui.checkbox(
                                &mut self.cfg.stack.normalize_sky_brightness,
                                "Normalize Sky Brightness (Twilight)",
                            )
                            .on_hover_text("Matches sky background brightness across frames during dusk/dawn/moonrise transitions");
                        });

                    // 4. Freeze Ground & Sky Mask
                    egui::CollapsingHeader::new("4. Freeze Ground & Sky Mask")
                        .default_open(true)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.radio_value(
                                    &mut self.cfg.stack.ground_mode,
                                    GroundMode::WindowStack,
                                    "Freeze+Stack",
                                )
                                .on_hover_text("Stacks foreground without star warping (clean static landscape)");
                                ui.radio_value(
                                    &mut self.cfg.stack.ground_mode,
                                    GroundMode::ReferenceOnly,
                                    "Ref Only",
                                )
                                .on_hover_text("Uses only the reference frame for foreground (preserves moving lights/trees/water)");
                                ui.radio_value(
                                    &mut self.cfg.stack.ground_mode,
                                    GroundMode::AllSky,
                                    "All Sky",
                                )
                                .on_hover_text("No ground mask — aligns and stacks the entire frame as sky");
                            });

                            if self.cfg.stack.ground_mode != GroundMode::AllSky {
                                ui.add(
                                    egui::Slider::new(&mut self.cfg.mask_feather_px, 0.0..=40.0)
                                        .text("Horizon Feather (px)"),
                                )
                                .on_hover_text("Gaussian blur width along the sky/ground boundary for seamless blending");
                                ui.horizontal_wrapped(|ui| {
                                    ui.selectable_value(&mut self.tool, CanvasTool::Pan, "Pan")
                                        .on_hover_text("Drag to pan viewport (P)");
                                    ui.selectable_value(
                                        &mut self.tool,
                                        CanvasTool::PaintSky,
                                        "Paint Sky",
                                    )
                                    .on_hover_text("Brush sky region in cyan (B)");
                                    ui.selectable_value(
                                        &mut self.tool,
                                        CanvasTool::EraseGround,
                                        "Erase Ground",
                                    )
                                    .on_hover_text("Erase foreground/ground from sky mask (E)");
                                    ui.selectable_value(
                                        &mut self.tool,
                                        CanvasTool::HorizonLine,
                                        "Horizon Line",
                                    )
                                    .on_hover_text("Click & drag a line across the horizon to split sky/ground (H)");
                                });
                                if matches!(
                                    self.tool,
                                    CanvasTool::PaintSky | CanvasTool::EraseGround
                                ) {
                                    ui.add(
                                        egui::Slider::new(&mut self.brush_radius_norm, 0.01..=0.20)
                                            .text("Brush Size"),
                                    )
                                    .on_hover_text("Shortcut: [ and ] keys");
                                }
                                ui.horizontal_wrapped(|ui| {
                                    if ui
                                        .add_enabled(
                                            !self.mask_undo_stack.is_empty(),
                                            egui::Button::new(crate::ui::icons::label(crate::ui::icons::ph::ARROW_COUNTER_CLOCKWISE, "Undo")).small(),
                                        )
                                        .on_hover_text("Undo last sky mask change (Ctrl+Z)")
                                        .clicked()
                                    {
                                        self.undo_mask();
                                    }
                                    if ui
                                        .small_button("Fill Sky")
                                        .on_hover_text("Mark entire image as sky")
                                        .clicked()
                                    {
                                        self.push_mask_undo();
                                        if let Some(m) = &mut self.sky_mask {
                                            m.alpha.fill(1.0);
                                            self.mask_tex_dirty = true;
                                        }
                                    }
                                    if ui
                                        .small_button("Clear (Ground)")
                                        .on_hover_text("Mark entire image as ground")
                                        .clicked()
                                    {
                                        self.push_mask_undo();
                                        if let Some(m) = &mut self.sky_mask {
                                            m.alpha.fill(0.0);
                                            self.mask_tex_dirty = true;
                                        }
                                    }
                                    if ui
                                        .small_button("Load PNG")
                                        .on_hover_text("Load grayscale PNG sky mask (white=sky, black=ground)")
                                        .clicked()
                                    {
                                        if let Some(p) = rfd::FileDialog::new()
                                            .add_filter("PNG", &["png"])
                                            .pick_file()
                                        {
                                            match SkyMask::load_png(&p) {
                                                Ok(m) => {
                                                    self.push_mask_undo();
                                                    self.sky_mask = Some(m);
                                                    self.mask_tex_dirty = true;
                                                    self.status_line = format!(
                                                        "Loaded sky mask from {}",
                                                        p.display()
                                                    );
                                                }
                                                Err(e) => {
                                                    self.status_line =
                                                        format!("Failed loading sky mask: {e}");
                                                }
                                            }
                                        }
                                    }
                                    if ui
                                        .small_button("Save PNG")
                                        .on_hover_text("Save current sky mask as grayscale PNG")
                                        .clicked()
                                    {
                                        if let Some(m) = &self.sky_mask {
                                            if let Some(p) = rfd::FileDialog::new()
                                                .set_file_name("sky_mask.png")
                                                .save_file()
                                            {
                                                match m.save_png(&p) {
                                                    Ok(()) => {
                                                        self.status_line = format!(
                                                            "Saved sky mask to {}",
                                                            p.display()
                                                        );
                                                    }
                                                    Err(e) => {
                                                        self.status_line = format!(
                                                            "Failed saving sky mask: {e}"
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                    }
                                });
                                ui.checkbox(&mut self.show_mask_overlay, "Show Sky Mask Overlay")
                                    .on_hover_text("Toggle cyan sky mask tint (M)");
                            }
                        });

                    // 5. Output & FFmpeg Video
                    egui::CollapsingHeader::new("5. Output & Video")
                        .default_open(false)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label("Input (non-RAW):");
                                ui.radio_value(
                                    &mut self.cfg.input_color,
                                    InputColorSpace::Srgb,
                                    "sRGB",
                                );
                                ui.radio_value(
                                    &mut self.cfg.input_color,
                                    InputColorSpace::Linear,
                                    "Linear",
                                );
                            });
                            ui.checkbox(&mut self.cfg.write_sequence, "Write Image Sequence");
                            if self.cfg.write_sequence {
                                ui.horizontal(|ui| {
                                    ui.radio_value(
                                        &mut self.cfg.output_format,
                                        OutputFormat::Tiff16,
                                        "16-bit TIFF",
                                    );
                                    ui.radio_value(
                                        &mut self.cfg.output_format,
                                        OutputFormat::Png16,
                                        "16-bit PNG",
                                    );
                                    ui.radio_value(
                                        &mut self.cfg.output_format,
                                        OutputFormat::Jpeg8,
                                        "JPEG",
                                    );
                                });
                            }
                            ui.horizontal(|ui| {
                                ui.label("Gamma:");
                                ui.radio_value(
                                    &mut self.cfg.output_gamma,
                                    OutputGamma::Srgb,
                                    "sRGB",
                                );
                                ui.radio_value(
                                    &mut self.cfg.output_gamma,
                                    OutputGamma::Rec709,
                                    "Rec.709",
                                );
                                ui.radio_value(
                                    &mut self.cfg.output_gamma,
                                    OutputGamma::Linear,
                                    "Linear",
                                );
                            });
                            ui.add(
                                egui::Slider::new(&mut self.cfg.exposure_stops, -2.0..=3.0)
                                    .text("Output EV"),
                            );

                            ui.separator();
                            ui.checkbox(&mut self.enable_video, "Direct FFmpeg Video Export");
                            if self.enable_video {
                                ui.horizontal(|ui| {
                                    ui.radio_value(
                                        &mut self.video_codec,
                                        VideoCodec::H264Mp4,
                                        "H.264",
                                    );
                                    ui.radio_value(
                                        &mut self.video_codec,
                                        VideoCodec::Hevc10Mp4,
                                        "HEVC 10b",
                                    );
                                    ui.radio_value(
                                        &mut self.video_codec,
                                        VideoCodec::ProRes422Hq,
                                        "ProRes",
                                    );
                                });
                                ui.horizontal(|ui| {
                                    ui.label("FPS:");
                                    ui.add(egui::DragValue::new(&mut self.video_fps).range(1..=120));
                                    ui.text_edit_singleline(&mut self.video_filename);
                                });
                            }

                            ui.separator();
                            ui.checkbox(
                                &mut self.enable_meteor_tiff,
                                "Bonus: Meteor Trails (Layered TIFF)",
                            )
                            .on_hover_text(
                                "Detect bright linear trails across all frames and save ONLY frames with trails as transparent 16-bit RGBA Photoshop layers (Tag 37724 / Lr16). Planes/satellites are tagged in layer names without deletion. Works alone even if 'Write Image Sequence' is unchecked.",
                            );
                            if self.enable_meteor_tiff {
                                ui.horizontal(|ui| {
                                    ui.label("Sensitivity:");
                                    ui.radio_value(
                                        &mut self.meteor_sensitivity,
                                        MeteorSensitivity::Low,
                                        "Low",
                                    );
                                    ui.radio_value(
                                        &mut self.meteor_sensitivity,
                                        MeteorSensitivity::Medium,
                                        "Medium",
                                    );
                                    ui.radio_value(
                                        &mut self.meteor_sensitivity,
                                        MeteorSensitivity::High,
                                        "High",
                                    );
                                });
                                ui.horizontal(|ui| {
                                    ui.label("Coords:");
                                    ui.radio_value(
                                        &mut self.meteor_align_to_ref,
                                        false,
                                        "Original",
                                    )
                                    .on_hover_text("Keep each meteor in its original captured sensor frame coordinates");
                                    ui.radio_value(
                                        &mut self.meteor_align_to_ref,
                                        true,
                                        "Align to Ref",
                                    )
                                    .on_hover_text("Star-align all meteor layers onto a single reference frame (Radiant composite)");
                                });
                                if self.meteor_align_to_ref {
                                    let ref_desc = if self.meteor_use_current_ref {
                                        format!("Current preview frame (#{})", self.current_frame_idx + 1)
                                    } else {
                                        "Auto (middle frame)".to_string()
                                    };
                                    ui.checkbox(
                                        &mut self.meteor_use_current_ref,
                                        "Use preview frame as anchor",
                                    )
                                    .on_hover_text(format!("Anchor reference frame: {}", ref_desc));
                                }
                                ui.horizontal(|ui| {
                                    ui.label("TIFF:");
                                    ui.text_edit_singleline(&mut self.meteor_filename);
                                });
                            }
                        });

                    // 6. Multi-Folder Batch Queue
                    let queue_title = format!("6. Batch Queue ({})", self.batch_queue.len());
                    egui::CollapsingHeader::new(queue_title)
                        .default_open(false)
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                let can_add_cur = !self.input_frames.is_empty();
                                if ui
                                    .add_enabled(can_add_cur, egui::Button::new("Add Current"))
                                    .clicked()
                                {
                                    self.add_current_to_queue();
                                }
                                if ui.button("Add Folders...").clicked() {
                                    if let Some(dirs) = rfd::FileDialog::new().pick_folders() {
                                        self.add_folders_to_queue(dirs);
                                    }
                                }
                                if !self.batch_queue.is_empty()
                                    && !self.is_batch_running
                                    && ui.small_button("Clear").clicked()
                                {
                                    self.batch_queue.clear();
                                    self.status_line = "Cleared batch queue.".into();
                                }
                            });

                            let mut remove_idx: Option<usize> = None;
                            for (i, job) in self.batch_queue.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "{}. {} ({} frames)",
                                            i + 1,
                                            job.label,
                                            job.input_frames.len()
                                        ))
                                        .small(),
                                    );
                                    if !self.is_batch_running && ui.small_button("x").clicked() {
                                        remove_idx = Some(i);
                                    }
                                });
                            }
                            if let Some(idx) = remove_idx {
                                self.batch_queue.remove(idx);
                            }

                            let can_run_queue = !self.batch_queue.is_empty()
                                && !self.is_batch_running
                                && !self.is_previewing;
                            if ui
                                .add_enabled(
                                    can_run_queue,
                                    egui::Button::new(format!(
                                        "Run Queue ({})",
                                        self.batch_queue.len()
                                    )),
                                )
                                .clicked()
                            {
                                self.start_batch_queue();
                            }
                        });
                });
            });
    }
}
