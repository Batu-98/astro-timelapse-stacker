use crate::prelude::*;
use crate::ui::icons::{label, ph};
use crate::ui::widgets::*;

impl TlStackApp {
    pub(crate) fn section_output(&mut self, ui: &mut egui::Ui) {
        toggle_row(ui, "Write image sequence", &mut self.cfg.write_sequence);
        if self.cfg.write_sequence {
            segmented(
                ui,
                &mut self.cfg.output_format,
                &[(OutputFormat::Tiff16, "TIFF 16"), (OutputFormat::Png16, "PNG 16"), (OutputFormat::Jpeg8, "JPEG")],
            );
        }
        ui.label(egui::RichText::new("Output gamma").weak());
        segmented(
            ui,
            &mut self.cfg.output_gamma,
            &[(OutputGamma::Srgb, "sRGB"), (OutputGamma::Rec709, "Rec.709"), (OutputGamma::Linear, "Linear")],
        );
        slider_row(
            ui,
            "Output EV",
            &mut self.cfg.exposure_stops,
            -2.0..=3.0,
            " EV",
            Some("Exposure applied to saved frames and video (does not change the preview's View EV)"),
        );

        sub_header(ui, "Video");
        toggle_row(ui, "Export video with FFmpeg", &mut self.enable_video)
            .on_hover_text("Streams frames straight into ffmpeg (must be on PATH)");
        if self.enable_video {
            let prev_codec = self.video_codec;
            segmented(
                ui,
                &mut self.video_codec,
                &[
                    (VideoCodec::H264Mp4, "H.264"),
                    (VideoCodec::Hevc10Mp4, "HEVC 10b"),
                    (VideoCodec::ProRes422Hq, "ProRes"),
                ],
            );
            if self.video_codec != prev_codec {
                let want_ext = self.video_codec.extension();
                let trimmed = self.video_filename.trim();
                let stem = trimmed
                    .strip_suffix(".mp4")
                    .or_else(|| trimmed.strip_suffix(".MP4"))
                    .or_else(|| trimmed.strip_suffix(".mov"))
                    .or_else(|| trimmed.strip_suffix(".MOV"))
                    .unwrap_or(trimmed);
                if !stem.is_empty() {
                    self.video_filename = format!("{stem}.{want_ext}");
                }
            }

            #[derive(Clone, Copy, PartialEq, Eq)]
            enum ResChoice {
                Original,
                Uhd4k,
                Qhd1440p,
                Fhd1080p,
                Custom,
            }
            let mut res_choice = match self.video_resolution {
                VideoResolution::Original => ResChoice::Original,
                VideoResolution::Uhd4k => ResChoice::Uhd4k,
                VideoResolution::Qhd1440p => ResChoice::Qhd1440p,
                VideoResolution::Fhd1080p => ResChoice::Fhd1080p,
                VideoResolution::Custom { .. } => ResChoice::Custom,
            };
            ui.label(egui::RichText::new("Resolution").weak());
            segmented(
                ui,
                &mut res_choice,
                &[
                    (ResChoice::Original, "Original"),
                    (ResChoice::Uhd4k, "4K"),
                    (ResChoice::Qhd1440p, "1440p"),
                    (ResChoice::Fhd1080p, "1080p"),
                    (ResChoice::Custom, "Custom"),
                ],
            );
            self.video_resolution = match res_choice {
                ResChoice::Original => VideoResolution::Original,
                ResChoice::Uhd4k => VideoResolution::Uhd4k,
                ResChoice::Qhd1440p => VideoResolution::Qhd1440p,
                ResChoice::Fhd1080p => VideoResolution::Fhd1080p,
                ResChoice::Custom => VideoResolution::Custom {
                    width: self.video_custom_w,
                    height: self.video_custom_h,
                },
            };
            if res_choice == ResChoice::Custom {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Size").weak());
                    ui.add(
                        egui::DragValue::new(&mut self.video_custom_w)
                            .range(64..=16384)
                            .speed(16.0)
                            .suffix(" px"),
                    );
                    ui.label("×");
                    ui.add(
                        egui::DragValue::new(&mut self.video_custom_h)
                            .range(64..=16384)
                            .speed(16.0)
                            .suffix(" px"),
                    );
                });
                self.video_resolution = VideoResolution::Custom {
                    width: self.video_custom_w,
                    height: self.video_custom_h,
                };
            } else {
                ui.label(egui::RichText::new("Aspect ratio").weak());
                segmented(
                    ui,
                    &mut self.video_aspect,
                    &[
                        (VideoAspect::Original, "Original"),
                        (VideoAspect::Widescreen16x9, "16:9"),
                        (VideoAspect::Vertical9x16, "9:16"),
                        (VideoAspect::Portrait4x5, "4:5"),
                    ],
                );
            }
            if res_choice == ResChoice::Custom || self.video_aspect != VideoAspect::Original {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Framing").weak());
                    segmented(
                        ui,
                        &mut self.video_fit_mode,
                        &[
                            (VideoFitMode::Crop, "Crop (Fill)"),
                            (VideoFitMode::Fit, "Fit (Bars)"),
                        ],
                    );
                });
            }

            ui.label(egui::RichText::new("Quality").weak());
            segmented(
                ui,
                &mut self.video_quality,
                &[
                    (VideoQuality::Balanced, "Balanced"),
                    (VideoQuality::High, "High"),
                    (VideoQuality::Archival, "Archival"),
                ],
            );

            slider_row(ui, "Frame rate", &mut self.video_fps, 1..=120, " fps", None);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("File").weak());
                ui.add(egui::TextEdit::singleline(&mut self.video_filename).desired_width(f32::INFINITY));
            });

            let qual_tag = self.video_quality.summary_for(self.video_codec);
            let dim_summary = if let Some(img) = &self.current_image {
                let (ow, oh) = self.cfg.orientation.output_dimensions(img.width, img.height);
                let (vw, vh) =
                    resolve_video_dimensions(ow, oh, self.video_resolution, self.video_aspect);
                format!("{vw} × {vh} · {qual_tag} · {} fps", self.video_fps)
            } else {
                format!("{qual_tag} · {} fps", self.video_fps)
            };
            ui.label(egui::RichText::new(format!("Output: {dim_summary}")).small().weak());
        }

        sub_header(ui, "Watermark");
        let mut wm_changed = false;
        if toggle_row(ui, "Apply watermark", &mut self.cfg.watermark.enabled)
            .on_hover_text("Composited in output gamma/sRGB space (straight-alpha) on both Proxy preview and full-res Export")
            .changed()
        {
            wm_changed = true;
        }
        if self.cfg.watermark.enabled {
            ui.horizontal(|ui| {
                if ui
                    .button(label(ph::IMAGE, "Select Image…"))
                    .on_hover_text("Choose a .png, .jpg, or .webp watermark image")
                    .clicked()
                {
                    if let Some(path) = rfd::FileDialog::new()
                        .add_filter("Watermark Image", &["png", "jpg", "jpeg", "webp"])
                        .pick_file()
                    {
                        self.cfg.watermark.image_path = Some(path);
                        self.watermark_cache_path = None;
                        wm_changed = true;
                    }
                }
                if let Some(ref p) = self.cfg.watermark.image_path.clone() {
                    let fname = p
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("watermark");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_button(ui, ph::X, "Clear watermark image", false).clicked() {
                            self.cfg.watermark.image_path = None;
                            self.watermark_cache_path = None;
                            self.watermark_cache_img = None;
                            wm_changed = true;
                        }
                        ui.add(egui::Label::new(egui::RichText::new(fname).small()).truncate())
                            .on_hover_text(p.display().to_string());
                    });
                } else {
                    ui.add(egui::Label::new(egui::RichText::new("No image selected").small().weak()).truncate());
                }
            });

            // 9-point Anchor selector (3x3 grid)
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Anchor").weak());
                egui::Grid::new("wm_anchor_grid")
                    .min_col_width(22.0)
                    .min_row_height(20.0)
                    .spacing(egui::vec2(2.0, 2.0))
                    .show(ui, |ui| {
                        ui.spacing_mut().button_padding = egui::vec2(2.0, 2.0);
                        let grid = [
                            [WatermarkAnchor::TopLeft, WatermarkAnchor::TopCenter, WatermarkAnchor::TopRight],
                            [WatermarkAnchor::MiddleLeft, WatermarkAnchor::Center, WatermarkAnchor::MiddleRight],
                            [WatermarkAnchor::BottomLeft, WatermarkAnchor::BottomCenter, WatermarkAnchor::BottomRight],
                        ];
                        for row in grid {
                            for anchor in row {
                                let selected = self.cfg.watermark.anchor == anchor;
                                let glyph = if selected { "●" } else { "·" };
                                if ui
                                    .add(
                                        egui::Button::new(glyph)
                                            .selected(selected)
                                            .min_size(egui::vec2(22.0, 20.0)),
                                    )
                                    .on_hover_text(anchor.label())
                                    .clicked()
                                {
                                    self.cfg.watermark.anchor = anchor;
                                    wm_changed = true;
                                }
                            }
                            ui.end_row();
                        }
                    });
                ui.add(
                    egui::Label::new(egui::RichText::new(self.cfg.watermark.anchor.label()).small().weak())
                        .truncate(),
                );
            });

            let prev_scale = self.cfg.watermark.scale_pct;
            slider_row(
                ui,
                "Scale",
                &mut self.cfg.watermark.scale_pct,
                1.0..=100.0,
                "%",
                Some("Watermark width as a percentage of output image width (identical on Proxy and Export)"),
            );
            if (self.cfg.watermark.scale_pct - prev_scale).abs() > 1e-4 {
                wm_changed = true;
            }

            let mut op_pct = self.cfg.watermark.opacity * 100.0;
            let prev_op = op_pct;
            slider_row(ui, "Opacity", &mut op_pct, 0.0..=100.0, "%", None);
            if (op_pct - prev_op).abs() > 1e-4 {
                self.cfg.watermark.opacity = (op_pct / 100.0).clamp(0.0, 1.0);
                wm_changed = true;
            }

            let prev_ox = self.cfg.watermark.offset_x_pct;
            slider_row(ui, "Offset X", &mut self.cfg.watermark.offset_x_pct, -50.0..=50.0, "%", None);
            if (self.cfg.watermark.offset_x_pct - prev_ox).abs() > 1e-4 {
                wm_changed = true;
            }

            let prev_oy = self.cfg.watermark.offset_y_pct;
            slider_row(ui, "Offset Y", &mut self.cfg.watermark.offset_y_pct, -50.0..=50.0, "%", None);
            if (self.cfg.watermark.offset_y_pct - prev_oy).abs() > 1e-4 {
                wm_changed = true;
            }

            // Saved Watermark Presets (stored in user config dir)
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Presets").weak());
                let mut picked_preset: Option<WatermarkPreset> = None;
                let mut delete_name: Option<String> = None;
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if !self.watermark_preset_name.trim().is_empty()
                        && self.watermark_presets.iter().any(|p| p.name == self.watermark_preset_name)
                        && icon_button(ui, ph::TRASH, "Delete selected watermark preset", false).clicked()
                    {
                        delete_name = Some(self.watermark_preset_name.clone());
                    }
                    let combo_w = (ui.available_width() - 8.0).clamp(80.0, 160.0);
                    egui::ComboBox::from_id_salt("wm_presets_combo")
                        .selected_text(if self.watermark_preset_name.trim().is_empty() {
                            "Choose saved…"
                        } else {
                            self.watermark_preset_name.as_str()
                        })
                        .width(combo_w)
                        .show_ui(ui, |ui| {
                            if self.watermark_presets.is_empty() {
                                ui.label(egui::RichText::new("No saved presets").small().weak());
                            } else {
                                for wp in &self.watermark_presets {
                                    if ui.selectable_label(self.watermark_preset_name == wp.name, &wp.name).clicked() {
                                        picked_preset = Some(wp.clone());
                                    }
                                }
                            }
                        });
                });
                if let Some(wp) = picked_preset {
                    self.watermark_preset_name = wp.name.clone();
                    self.cfg.watermark = wp.config;
                    self.cfg.watermark.enabled = true;
                    self.watermark_cache_path = None;
                    wm_changed = true;
                    self.notify(ToastKind::Success, format!("Loaded watermark preset '{}'", wp.name));
                }
                if let Some(name) = delete_name {
                    match delete_watermark_preset(&name) {
                        Ok(()) => {
                            self.watermark_presets = list_watermark_presets();
                            self.watermark_preset_name.clear();
                            self.notify(ToastKind::Info, format!("Deleted watermark preset '{name}'"));
                        }
                        Err(e) => self.notify(ToastKind::Error, format!("Failed deleting watermark preset: {e}")),
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let can_save = !self.watermark_preset_name.trim().is_empty();
                    if ui
                        .add_enabled(can_save, egui::Button::new("Save"))
                        .on_hover_text(format!("Save to {}", watermark_presets_dir().display()))
                        .clicked()
                    {
                        let preset = WatermarkPreset {
                            name: self.watermark_preset_name.trim().to_string(),
                            config: self.cfg.watermark.clone(),
                        };
                        match save_watermark_preset(&preset) {
                            Ok(_) => {
                                self.watermark_presets = list_watermark_presets();
                                self.notify(
                                    ToastKind::Success,
                                    format!("Saved watermark preset '{}'", preset.name),
                                );
                            }
                            Err(e) => self.notify(ToastKind::Error, format!("Failed saving watermark preset: {e}")),
                        }
                    }
                    let field_w = ui.available_width().max(40.0);
                    let field_h = ui.spacing().interact_size.y;
                    ui.add_sized(
                        [field_w, field_h],
                        egui::TextEdit::singleline(&mut self.watermark_preset_name).hint_text("Preset name…"),
                    );
                });
            });
        }
        if wm_changed {
            self.schedule_preview_refresh();
        }

        ui.add_space(4.0);
        egui::CollapsingHeader::new(label(ph::SLIDERS_HORIZONTAL, "Advanced"))
            .id_salt("output_advanced")
            .default_open(self.enable_meteor_tiff)
            .show(ui, |ui| {
                ui.label(egui::RichText::new("Input gamma (non-RAW files)").weak());
                segmented(
                    ui,
                    &mut self.cfg.input_color,
                    &[(InputColorSpace::Srgb, "sRGB"), (InputColorSpace::Linear, "Linear")],
                );

                sub_header(ui, "Meteor trails");
                toggle_row(ui, "Layered TIFF of meteor frames", &mut self.enable_meteor_tiff).on_hover_text(
                    "Detect bright linear trails across all frames and save ONLY frames with trails as transparent 16-bit RGBA Photoshop layers (Tag 37724 / Lr16). Planes/satellites are tagged in layer names without deletion. Works alone even if 'Write image sequence' is off.",
                );
                if self.enable_meteor_tiff {
                    ui.label(egui::RichText::new("Sensitivity").weak());
                    segmented(
                        ui,
                        &mut self.meteor_sensitivity,
                        &[
                            (MeteorSensitivity::Low, "Low"),
                            (MeteorSensitivity::Medium, "Medium"),
                            (MeteorSensitivity::High, "High"),
                        ],
                    );
                    ui.label(egui::RichText::new("Coordinates").weak());
                    segmented(ui, &mut self.meteor_align_to_ref, &[(false, "Original"), (true, "Align to ref")])
                        .on_hover_text("Original keeps each meteor where it was captured; Align to ref star-aligns all layers onto one reference frame (radiant composite).");
                    if self.meteor_align_to_ref {
                        let ref_desc = if self.meteor_use_current_ref {
                            format!("Current preview frame (#{})", self.current_frame_idx + 1)
                        } else {
                            "Auto (middle frame)".to_string()
                        };
                        toggle_row(ui, "Use preview frame as anchor", &mut self.meteor_use_current_ref)
                            .on_hover_text(format!("Anchor reference frame: {ref_desc}"));
                    }
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("TIFF").weak());
                        ui.add(egui::TextEdit::singleline(&mut self.meteor_filename).desired_width(f32::INFINITY));
                    });
                }
            });
    }
}
