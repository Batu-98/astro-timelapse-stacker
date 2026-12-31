use crate::actions::sidecar::ResetKind;
use crate::prelude::*;
use crate::ui::curve_editor::curve_editor;
use crate::ui::icons::ph;
use crate::ui::widgets::*;

/// Which tone curve the editor shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CurveChannel {
    #[default]
    Rgb,
    Red,
    Green,
    Blue,
}

impl TlStackApp {
    /// `Photo Adjustments & Masks` card: develop sliders, tone curves, Holy Grail and sidecars.
    pub(crate) fn section_develop(&mut self, ui: &mut egui::Ui) {
        let before = self.cfg.develop.clone();
        let p = crate::ui::theme::palette(ui.visuals());

        toggle_row(ui, "Enable adjustments", &mut self.cfg.develop.enabled)
            .on_hover_text("Master switch: off leaves every frame exactly as stacked, whatever the values below");
        let mut undone = false;
        let reset = ui.horizontal(|ui| {
            let reset = ui
                .button(crate::ui::icons::label(ph::ARROW_COUNTER_CLOCKWISE, "Reset all"))
                .on_hover_text(
                    "Set every adjustment and curve back to neutral. Keyframes are kept: values they control stay as keyed, use Clear all below to drop them",
                )
                .clicked();
            if self.can_undo_reset(ResetKind::Adjustments) {
                undone = ui.button("Undo").on_hover_text("Bring back the adjustments from before Reset all").clicked();
            }
            reset
        });
        if reset.inner {
            self.reset_develop();
            return;
        }
        if undone {
            self.undo_reset();
            return;
        }

        self.crop_block(ui);

        let has_stack = self.stacked_preview.is_some();
        let sky_level_stale = self.sky_level_stale;
        let show_flicker_note = !self.cfg.flicker.is_active() && self.output_mode != OutputMode::SingleImage;
        let mut auto_stretch = false;

        let channel = &mut self.curve_channel;
        let d = &mut self.cfg.develop;
        ui.add_enabled_ui(d.enabled, |ui| {
            let slider = |ui: &mut egui::Ui, name: &str, v: &mut f32, lo: f32, hi: f32, tip: &str| {
                slider_row_reset(ui, name, v, lo..=hi, "", Some(tip), 0.0);
            };
            sub_header(ui, "White balance");
            slider(
                ui,
                "Temperature",
                &mut d.temperature,
                -100.0,
                100.0,
                "Cooler (blue) to warmer (yellow), relative to the camera's white balance",
            );
            slider(ui, "Tint", &mut d.tint, -100.0, 100.0, "Green to magenta");

            sub_header(ui, "Stretch");
            auto_stretch = ui
                .add_enabled(has_stack, egui::Button::new("Auto"))
                .on_hover_text(
                    "Measures the sky of this stack once and sets both sliders. The values then stay the same for every frame, so they add no flicker. Made for night skies",
                )
                .on_disabled_hover_text("Press Run Preview Window first: Auto measures the stacked picture")
                .clicked();
            slider(
                ui,
                "Amount",
                &mut d.stretch,
                0.0,
                100.0,
                "Opens the faint sky and holds bright stars back, without changing colours. Use it for night sequences, not for sunset or sunrise",
            );
            ui.add_enabled_ui(d.sky_level > 0.0, |ui| {
                slider(
                    ui,
                    "Sky black",
                    &mut d.sky_black,
                    0.0,
                    MAX_SKY_BLACK,
                    "How much of the darkest sky becomes black. More contrast, but also more noise and flicker",
                );
            })
            .response
            .on_disabled_hover_text("Press Auto first: it measures how dark the sky is");
            if sky_level_stale && d.sky_level > 0.0 && d.needs_stretch() {
                info_box(ui, ph::INFO, "Sky black still uses an older measurement of the sky. Press Run Preview Window to measure it again.");
            }
            if show_flicker_note && d.needs_stretch() {
                info_box(
                    ui,
                    ph::INFO,
                    "Stretch makes small brightness jumps easier to see. Switch on Anti-Flicker in Astro Settings.",
                );
            }

            sub_header(ui, "Tone");
            slider_row_reset(ui, "Exposure", &mut d.exposure, -5.0..=5.0, " EV", Some("Overall brightness in stops"), 0.0);
            slider(ui, "Contrast", &mut d.contrast, -100.0, 100.0, "Difference between dark and bright tones");
            slider(ui, "Highlights", &mut d.highlights, -100.0, 100.0, "Brightness of the bright tones only");
            slider(ui, "Shadows", &mut d.shadows, -100.0, 100.0, "Brightness of the dark tones only");
            slider(ui, "Whites", &mut d.whites, -100.0, 100.0, "Where the brightest tones clip to white");
            slider(ui, "Blacks", &mut d.blacks, -100.0, 100.0, "Where the darkest tones clip to black");

            sub_header(ui, "Presence");
            slider(
                ui,
                "Texture",
                &mut d.texture,
                -100.0,
                100.0,
                "Fine detail contrast; negative values smooth. Scales with image size",
            );
            slider(
                ui,
                "Clarity",
                &mut d.clarity,
                -100.0,
                100.0,
                "Mid-tone local contrast over a wide radius. Scales with image size",
            );
            slider(
                ui,
                "Dehaze",
                &mut d.dehaze,
                0.0,
                100.0,
                "Removes the veil of haze and light pollution, so the Milky Way and clouds stand out. The sky gets darker; high values also bring out noise",
            );
            slider(
                ui,
                "Deblur",
                &mut d.deblur,
                0.0,
                100.0,
                "Light sharpening that holds back on strong edges, so no halos",
            );
            slider(
                ui,
                "Vibrance",
                &mut d.vibrance,
                -100.0,
                100.0,
                "Colour strength of muted colours; already saturated colours are left alone",
            );
            slider(ui, "Saturation", &mut d.saturation, -100.0, 100.0, "Colour strength of everything");

            sub_header(ui, "Tone curve");
            segmented(
                ui,
                channel,
                &[
                    (CurveChannel::Rgb, "RGB"),
                    (CurveChannel::Red, "R"),
                    (CurveChannel::Green, "G"),
                    (CurveChannel::Blue, "B"),
                ],
            );
            let (curve, colour, salt) = match *channel {
                CurveChannel::Rgb => (&mut d.curves.rgb, p.text, "rgb"),
                CurveChannel::Red => (&mut d.curves.red, egui::Color32::from_rgb(0xEF, 0x5B, 0x5B), "r"),
                CurveChannel::Green => (&mut d.curves.green, egui::Color32::from_rgb(0x4C, 0xC3, 0x8A), "g"),
                CurveChannel::Blue => (&mut d.curves.blue, egui::Color32::from_rgb(0x5B, 0x8C, 0xFF), "b"),
            };
            curve_editor(ui, salt, curve, colour);
            if !curve.is_identity() && ui.small_button("Reset this curve").clicked() {
                *curve = CurvePoints::default();
            }
        });

        if auto_stretch {
            self.auto_stretch();
        }
        if self.cfg.develop != before {
            self.on_develop_edited(&before);
        }

        self.mask_layers_block(ui);
        self.holy_grail_block(ui);
        self.sidecar_block(ui);
    }

    fn holy_grail_block(&mut self, ui: &mut egui::Ui) {
        sub_header(ui, "Holy Grail");
        let was = self.cfg.keyframes.exif_compensation;
        toggle_row(ui, "Smooth exposure steps", &mut self.cfg.keyframes.exif_compensation).on_hover_text(
            "Day-to-night ramps: ISO, shutter and aperture changes read from the metadata are spread into gradual ramps, so brightness no longer jumps where the camera settings changed. The first and last frame keep their brightness",
        );
        if was != self.cfg.keyframes.exif_compensation {
            // This changes the stacked frame itself, not only how it is developed.
            self.stacked_preview = None;
            self.corrected_preview = None;
            self.preview_meteors = None;
            self.stacked_tex = None;
            self.textures_dirty = true;
        }

        let name = self.current_frame_key();
        let count = self.cfg.keyframes.keyframes.len();
        let on_key = name.as_deref().is_some_and(|n| self.cfg.keyframes.has(n));
        ui.label(
            egui::RichText::new(match (count, on_key) {
                (0, _) => "No keyframes: the adjustments above apply to every frame".to_string(),
                (n, true) => format!("{n} keyframe(s) · this frame is a keyframe"),
                (n, false) => format!("{n} keyframe(s) · this frame is interpolated"),
            })
            .small()
            .weak(),
        );
        ui.horizontal_wrapped(|ui| {
            let can = name.is_some() && self.cfg.develop.enabled;
            if ui
                .add_enabled(can, egui::Button::new(crate::ui::icons::label(ph::PLUS, "Set keyframe")))
                .on_hover_text(
                    "Pin Exposure, Temperature, Tint and the RGB curve on this frame; frames between keyframes change smoothly",
                )
                .clicked()
            {
                self.set_keyframe_here();
            }
            if ui
                .add_enabled(on_key, egui::Button::new(crate::ui::icons::label(ph::TRASH, "Remove")))
                .on_hover_text("Remove the keyframe on this frame")
                .clicked()
            {
                if let Some(n) = &name {
                    self.cfg.keyframes.remove(n);
                    self.sync_develop_to_frame();
                }
            }
            if count > 0 && ui.button("Clear all").on_hover_text("Remove every keyframe").clicked() {
                self.clear_keyframes();
            }
            if self.can_undo_reset(ResetKind::Keyframes)
                && ui.button("Undo").on_hover_text("Bring back the keyframes from before Clear all").clicked()
            {
                self.undo_reset();
            }
        });
        if count > 0 {
            info_box(
                ui,
                ph::INFO,
                "With keyframes present, changing Exposure, Temperature, Tint or the RGB curve sets a keyframe on the current frame.",
            );
        }
    }

    fn sidecar_block(&mut self, ui: &mut egui::Ui) {
        sub_header(ui, "Sidecar");
        let has_dir = self.input_dir.is_some();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(has_dir, egui::Button::new(crate::ui::icons::label(ph::FLOPPY_DISK, "Save sidecar")))
                .on_hover_text(format!(
                    "Write these adjustments, curves, keyframes, crop and mask layers to {SIDECAR_FILE_NAME} in the photo folder. The photos themselves are never changed; the file is loaded automatically next time"
                ))
                .clicked()
            {
                self.save_sidecar();
            }
            if ui
                .add_enabled(has_dir, egui::Button::new(crate::ui::icons::label(ph::FILE_PLUS, "Import XMP")))
                .on_hover_text(
                    "Read white balance, exposure and tone curves from Lightroom / Camera Raw .xmp files next to the photos. Read only: the .xmp files are never written",
                )
                .clicked()
            {
                self.import_xmp();
            }
        });
        if has_dir && self.sidecar_is_unsaved() {
            ui.label(
                egui::RichText::new("Adjustments not saved to the sidecar yet")
                    .small()
                    .color(crate::ui::theme::palette(ui.visuals()).warn),
            );
        }
    }
}
