use crate::prelude::*;
use crate::ui::icons::ph;
use crate::ui::widgets::*;
use tlstack_core::RcAstroSettings;

impl TlStackApp {
    /// `Astro Settings` card: every option is an independent ON/OFF switch.
    pub(crate) fn section_astro(&mut self, ui: &mut egui::Ui) {
        let before = self.cfg.astro;

        sub_header(ui, "Anti-flicker");
        toggle_row(ui, "Anti-flicker", &mut self.cfg.flicker.enabled).on_hover_text(
            "Removes frame-to-frame brightness jitter and abrupt exposure steps while keeping the overall sunset / moonrise ramp",
        );
        if self.cfg.flicker.enabled {
            slider_row(
                ui,
                "Strength",
                &mut self.cfg.flicker.strength,
                0.0..=1.0,
                "",
                Some("0 = untouched, 1 = every frame moved onto the smoothed brightness curve"),
            );
            slider_row(
                ui,
                "Smoothing window",
                &mut self.cfg.flicker.radius_frames,
                3..=60,
                " frames",
                Some("Half-width of the brightness smoothing window; longer removes slower flicker but follows fast ramps less closely"),
            );
            info_box(
                ui,
                ph::INFO,
                "Applied on export only: the whole sequence is measured in a first pass, so a single-window preview cannot show it.",
            );
        }

        sub_header(ui, "Stars");
        toggle_row(ui, "Star saturation", &mut self.cfg.astro.star_saturation_enabled)
            .on_hover_text("Boosts the colour of star light through a soft star mask; the sky background is left alone");
        if self.cfg.astro.star_saturation_enabled {
            slider_row(
                ui,
                "Saturation",
                &mut self.cfg.astro.star_saturation,
                0.0..=3.0,
                "x",
                Some("1.0 = unchanged; clipped white star cores stay white"),
            );
            slider_row(
                ui,
                "Mask feather",
                &mut self.cfg.astro.star_mask_feather,
                0.0..=12.0,
                "",
                Some("Soft edge of the star mask, proportional to image size (pixels at a 1600 px short edge)"),
            );
        }
        toggle_row(ui, "Star shape correction", &mut self.cfg.astro.star_shape_enabled).on_hover_text(
            "Puts the light that the lens smears towards the edges and corners back into the star. Stars that are drawn out equally over the whole frame, as by a tracking error, are not changed",
        );
        if self.cfg.astro.star_shape_enabled {
            slider_row(
                ui,
                "Strength",
                &mut self.cfg.astro.star_shape_strength,
                0.0..=1.0,
                "",
                Some("Mixes the original (0) and the corrected stars (1)"),
            );
            let skipped = self.preview_star_correction.as_ref().filter(|s| s.skipped.is_some());
            if self.rc_astro_in_use().bxt_enabled {
                info_box(ui, ph::INFO, "Star shape correction is skipped: BlurXTerminator already corrects star shapes.");
            } else if self.star_shape_preview_outdated() {
                info_box(ui, ph::INFO, "Run Preview Window again to see the corrected stars.");
            } else if let Some(report) = skipped.filter(|_| self.stacked_preview.is_some()) {
                info_box(ui, ph::WARNING, report.to_string());
            } else {
                info_box(
                    ui,
                    ph::INFO,
                    "Learns the lens smear from this sequence first (adds a short step at the start). The preview has only one stack, so it corrects fewer faint stars than the export.",
                );
            }
        }
        toggle_row(ui, "Star reduction", &mut self.cfg.astro.star_reduction_enabled)
            .on_hover_text("Pulls star halos in towards the core; cores keep their brightness and no dark ring is created");
        if self.cfg.astro.star_reduction_enabled {
            slider_row(
                ui,
                "Reduction",
                &mut self.cfg.astro.star_reduction_strength,
                0.0..=1.0,
                "",
                Some("How far star halos are pulled in"),
            );
        }

        sub_header(ui, "Colour");
        toggle_row(ui, "Star colour calibration", &mut self.cfg.astro.color_calibration_enabled).on_hover_text(
            "Removes the colour cast from the stars without shifting the sky background or foreground",
        );
        if self.cfg.astro.color_calibration_enabled {
            segmented(
                ui,
                &mut self.cfg.astro.star_color_mode,
                &[(StarColorMode::CatalogFree, "Median star"), (StarColorMode::Photometric, "Gaia catalog")],
            )
            .on_hover_text(
                "Median star: the average star of the field is taken as white; works without a catalog.\nGaia catalog: finds where the camera points and gives the stars their measured Gaia colours, with a sun-like star white. Needs the star catalog (Settings) and a field of about 8° or wider; other frames use the median star",
            );
            if let Some(problem) = self.star_color_problem() {
                info_box(ui, ph::INFO, problem);
            }
        }
        toggle_row(ui, "Chroma denoise", &mut self.cfg.astro.chroma_denoise_enabled)
            .on_hover_text("Removes colour noise only; luminance detail and star colour are protected");
        if self.cfg.astro.chroma_denoise_enabled {
            slider_row(
                ui,
                "Denoise",
                &mut self.cfg.astro.chroma_denoise_strength,
                0.0..=1.0,
                "",
                Some("Chroma denoise strength; the radius is proportional to image size"),
            );
        }

        if self.rc_astro_on {
            self.rc_astro_rows(ui);
        }
        // Also after the switch in Program Settings went off: the processed preview stays on screen.
        if self.rc_astro_preview_outdated() {
            info_box(ui, ph::INFO, "RC Astro settings changed: run Preview Window again to see them.");
        }

        if self.cfg.astro != before {
            self.schedule_preview_refresh();
        }
        let in_use = self.cfg.astro.is_active() || self.star_shape_in_use() || self.rc_astro_in_use().is_active();
        if in_use && self.stacked_preview.is_none() {
            ui.add_space(4.0);
            info_box(ui, ph::INFO, "Run Preview Window to see these on the stacked frame.");
        }
    }

    /// The user's own BlurXTerminator and NoiseXTerminator; shown while they are allowed in
    /// Program Settings.
    fn rc_astro_rows(&mut self, ui: &mut egui::Ui) {
        sub_header(ui, "RC Astro");
        let (bxt_ok, nxt_ok) = self.rc_astro_status.licences();
        let no_mask = self.astro_mask().is_none();
        let rc = &mut self.cfg.rc_astro;
        // A tool that is already on (from a preset) can always be turned off.
        ui.add_enabled_ui(bxt_ok || rc.bxt_enabled, |ui| {
            toggle_row(ui, "BlurXTerminator", &mut rc.bxt_enabled)
                .on_hover_text("Makes stars small and round, also in the corners of the picture. Changes the sky only")
                .on_disabled_hover_text("Not licensed on this computer");
        });
        if rc.bxt_enabled {
            slider_row(
                ui,
                "Sharpen",
                &mut rc.bxt_sharpen,
                0.0..=RcAstroSettings::MAX_SHARPEN,
                "",
                Some("For stars and fine detail alike; 0 only corrects star shapes"),
            );
            if no_mask {
                info_box(
                    ui,
                    ph::INFO,
                    "Without a sky mask the ground is sharpened too, and a bright line can show along the ridge.",
                );
            }
        }
        ui.add_enabled_ui(nxt_ok || rc.nxt_enabled, |ui| {
            toggle_row(ui, "NoiseXTerminator", &mut rc.nxt_enabled)
                .on_hover_text("Removes noise from the whole picture, sky and ground")
                .on_disabled_hover_text("Not licensed on this computer");
        });
        if rc.nxt_enabled {
            slider_row(ui, "Denoise", &mut rc.nxt_denoise, 0.0..=1.0, "", Some("Brightness noise"));
            slider_row(ui, "Colour denoise", &mut rc.nxt_color, 0.0..=1.0, "", Some("Colour noise"));
        }
        for (on, licensed, name) in
            [(rc.bxt_enabled, bxt_ok, "BlurXTerminator"), (rc.nxt_enabled, nxt_ok, "NoiseXTerminator")]
        {
            if on && !licensed {
                info_box(ui, ph::WARNING, format!("{name} is not licensed on this computer. A run would stop."));
            }
        }
        if rc.is_active() {
            info_box(
                ui,
                ph::INFO,
                "Slow: 10 to 20 s for each tool per 24 MP frame on a fast GPU.",
            );
        }
    }
}
