use crate::prelude::*;
use crate::ui::icons::ph;
use crate::ui::widgets::*;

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
            "Makes stars drawn out by tracking drift, wind or lens coma round again. Only stars that are clearly elongated are changed, only inside their own outline, and close double stars are left alone",
        );
        if self.cfg.astro.star_shape_enabled {
            slider_row(
                ui,
                "Strength",
                &mut self.cfg.astro.star_shape_strength,
                0.0..=1.0,
                "",
                Some("How far an elongated star is pulled towards round: 1 = fully round"),
            );
            slider_row(
                ui,
                "Elongation threshold",
                &mut self.cfg.astro.star_shape_threshold,
                0.05..=0.6,
                "",
                Some("How elongated a star must be before it is corrected: 0 = round, 0.5 = twice as long as wide. Lower corrects more stars"),
            );
            info_box(
                ui,
                ph::INFO,
                "Stars only a pixel or two wide cannot be measured and are skipped, so the small preview shows less of this than the full-size export.",
            );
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

        if self.cfg.astro != before {
            self.schedule_preview_refresh();
        }
        if self.cfg.astro.is_active() && self.stacked_preview.is_none() {
            ui.add_space(4.0);
            info_box(ui, ph::INFO, "Run Preview Window to see these on the stacked frame.");
        }
    }
}
