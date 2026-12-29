use crate::prelude::*;
use crate::ui::icons::{label, ph};
use crate::ui::theme::palette;
use crate::ui::widgets::*;

impl TlStackApp {
    pub(crate) fn section_output(&mut self, ui: &mut egui::Ui) {
        segmented(
            ui,
            &mut self.output_mode,
            &[(OutputMode::Timelapse, "Timelapse"), (OutputMode::SingleImage, "Single image")],
        );
        ui.add_space(4.0);
        match self.output_mode {
            OutputMode::Timelapse => self.output_timelapse(ui),
            OutputMode::SingleImage => self.output_single_image(ui),
        }
        self.output_look(ui);
        let fits_only = self.fits_only_output();
        let watermark = ui.add_enabled_ui(!fits_only, |ui| self.output_watermark(ui)).response;
        if fits_only {
            watermark.on_hover_text("FITS is saved without a watermark");
        }
    }

    /// One image from all included frames: what goes in, the memory it takes, format and name.
    fn output_single_image(&mut self, ui: &mut egui::Ui) {
        ui.label(self.single_image_info());
        if let Some(img) = &self.current_image {
            let gb = |bytes: u64| bytes as f64 / (1u64 << 30) as f64;
            let required = single_image_required_bytes(self.enabled_frame_count(), img.width, img.height);
            let available = self.free_ram(ui.input(|i| i.time));
            let free = available.map(|b| format!(" ({:.1} GB free)", gb(b))).unwrap_or_default();
            let need = format!("~{:.1} GB RAM{free}", gb(required));
            if self.single_image_shortfall(available).is_some() {
                let text = egui::RichText::new(format!("{need}, will run in parts")).small();
                ui.label(text.color(palette(ui.visuals()).warn)).on_hover_text(
                    "Not enough free memory for all frames at once. Processing in parts uses a \
                     temporary file in the output folder and gives the same result.",
                );
            } else {
                ui.label(egui::RichText::new(need).small().weak());
            }
        }
        if self.mask_untouched && self.cfg.stack.ground_mode != GroundMode::AllSky {
            info_box(ui, ph::MOUNTAINS, "Paint a sky mask to keep the foreground sharp.");
        }
        self.output_format_row(ui);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("File").weak());
            ui.add(egui::TextEdit::singleline(&mut self.single_image_filename).desired_width(f32::INFINITY))
                .on_hover_text("Name without extension. An existing file is kept: the new one gets _2, _3 and so on.");
        });
    }

    fn output_format_row(&mut self, ui: &mut egui::Ui) {
        segmented(
            ui,
            &mut self.cfg.output_format,
            &[(OutputFormat::Tiff16, "TIFF 16"), (OutputFormat::Png16, "PNG 16"), (OutputFormat::Jpeg8, "JPEG"), (OutputFormat::Fits32, "FITS 32")],
        );
    }

    /// Whether the picture is saved as FITS only, so a watermark has nothing to act on.
    /// Video still uses it.
    pub(crate) fn fits_only_output(&self) -> bool {
        self.cfg.output_format == OutputFormat::Fits32
            && match self.output_mode {
                OutputMode::SingleImage => true,
                OutputMode::Timelapse => self.cfg.write_sequence && !self.enable_video,
            }
    }

    /// Whether nothing uses the output gamma: FITS only, and no meteor layers either.
    pub(crate) fn gamma_unused(&self) -> bool {
        self.fits_only_output() && (self.output_mode == OutputMode::SingleImage || !self.enable_meteor_tiff)
    }

    /// Frame count and reference frame of the single image, e.g. `24 frames · ref #112`.
    pub(crate) fn single_image_info(&self) -> String {
        let reference = self
            .reference_enabled_pos()
            .and_then(|pos| self.frame_enabled.iter().enumerate().filter(|(_, &on)| on).nth(pos))
            .map(|(i, _)| format!(" · ref #{}", i + 1))
            .unwrap_or_default();
        format!("{} frames{reference}", self.enabled_frame_count())
    }

    /// Free RAM, read again at most once per second (`now` is egui's clock).
    fn free_ram(&mut self, now: f64) -> Option<u64> {
        match self.free_ram_read {
            Some((at, free)) if now - at < 1.0 => free,
            _ => {
                let free = available_memory_bytes();
                self.free_ram_read = Some((now, free));
                free
            }
        }
    }

    /// Shown under the video switch while there is no ffmpeg to write the video with.
    fn ffmpeg_note(&mut self, ui: &mut egui::Ui) {
        let (text, button) = if self.is_ffmpeg_downloading() {
            ("FFmpeg is being downloaded.", "Show")
        } else if self.ffmpeg_needs_install() {
            ("FFmpeg is missing or does not work. No video can be written without it.", "Set up FFmpeg…")
        } else {
            return;
        };
        let warn = palette(ui.visuals()).warn;
        ui.label(egui::RichText::new(text).small().color(warn));
        if ui.button(button).clicked() {
            self.show_settings = true;
        }
    }

    fn output_timelapse(&mut self, ui: &mut egui::Ui) {
        toggle_row(ui, "Image sequence", &mut self.cfg.write_sequence);
        if self.cfg.write_sequence {
            self.output_format_row(ui);
        }

        toggle_row(ui, "Video", &mut self.enable_video)
            .on_hover_text("Written with the free program FFmpeg, which you can install in Settings");
        if self.enable_video {
            self.ffmpeg_note(ui);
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
                let sensor = (img.width, img.height);
                let (ow, oh) = self.cfg.crop.output_dimensions(sensor, self.cfg.orientation);
                let (vw, vh) =
                    resolve_video_dimensions(ow, oh, self.video_resolution, self.video_aspect);
                let cropped = self.cfg.crop.pixels(sensor, self.cfg.orientation).is_some();
                if cropped && video_cuts_crop((ow, oh), (vw, vh)) {
                    info_box(
                        ui,
                        ph::INFO,
                        match self.video_fit_mode {
                            VideoFitMode::Crop => "The video has another aspect ratio than the crop, so it is cut again.",
                            VideoFitMode::Fit => "The video has another aspect ratio than the crop, so it gets black bars.",
                        },
                    );
                }
                format!("{vw} × {vh} · {qual_tag} · {} fps", self.video_fps)
            } else {
                format!("{qual_tag} · {} fps", self.video_fps)
            };
            ui.label(egui::RichText::new(format!("Output: {dim_summary}")).small().weak());
        }

        toggle_row(ui, "Meteor layers", &mut self.enable_meteor_tiff).on_hover_text(
            "Detect bright linear trails across all frames and save ONLY frames with trails as transparent 16-bit RGBA Photoshop layers (Tag 37724 / Lr16). Planes/satellites are tagged in layer names without deletion. Works alone even if 'Image sequence' is off.",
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
    }

    /// Settings shared by both modes.
    fn output_look(&mut self, ui: &mut egui::Ui) {
        sub_header(ui, "Look");
        ui.label(egui::RichText::new("Output gamma").weak());
        ui.add_enabled_ui(!self.gamma_unused(), |ui| {
            segmented(
                ui,
                &mut self.cfg.output_gamma,
                &[(OutputGamma::Srgb, "sRGB"), (OutputGamma::Rec709, "Rec.709"), (OutputGamma::Linear, "Linear")],
            );
        })
        .response
        .on_hover_text(if self.gamma_unused() { "FITS is always saved linear" } else { "Transfer curve of saved frames and video" });
        slider_row(
            ui,
            "Output EV",
            &mut self.cfg.exposure_stops,
            -2.0..=3.0,
            " EV",
            Some("Exposure applied to saved frames and video (does not change the preview's View EV)"),
        );
    }

    fn output_watermark(&mut self, ui: &mut egui::Ui) {
        let mut wm_changed = false;
        ui.add_space(4.0);
        egui::CollapsingHeader::new("Watermark")
            .id_salt("output_watermark")
            .default_open(self.cfg.watermark.enabled)
            .show(ui, |ui| {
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
            });
        if wm_changed {
            self.schedule_preview_refresh();
        }
    }
}

/// The video has another shape than the cropped picture. Rounding to even sides does not count.
fn video_cuts_crop(shown: (u32, u32), video: (u32, u32)) -> bool {
    let ratio = |(w, h): (u32, u32)| w.max(1) as f32 / h.max(1) as f32;
    (ratio(shown) / ratio(video) - 1.0).abs() > 0.01
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_video_note_shows_only_for_another_ratio() {
        assert!(!video_cuts_crop((6000, 3374), (3840, 2160)));
        assert!(!video_cuts_crop((506, 900), (1080, 1920)));
        assert!(video_cuts_crop((3200, 4000), (3840, 2160)));
    }
}
