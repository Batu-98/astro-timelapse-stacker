use crate::prelude::*;
use crate::ui::widgets::*;

impl TlStackApp {
    pub(crate) fn section_align(&mut self, ui: &mut egui::Ui) {
        ui.label(egui::RichText::new("Stacking method").weak());
        segmented(
            ui,
            &mut self.mode_choice,
            &[
                (StackModeChoice::KappaSigma, "Kappa-Sigma"),
                (StackModeChoice::Mean, "Mean"),
                (StackModeChoice::Median, "Median"),
            ],
        )
        .on_hover_text(
            "Kappa-Sigma rejects satellite/airplane trails while keeping full SNR. Mean is a fast plain average. Median rejects outliers strongly with slightly more noise.",
        );
        if self.mode_choice == StackModeChoice::KappaSigma {
            slider_row(
                ui,
                "Sigma kappa",
                &mut self.kappa,
                1.5..=4.0,
                "",
                Some("Outlier clipping threshold (2.0–2.5 recommended for removing satellites/airplanes)"),
            );
            if self.cfg.window_size == 2 {
                toggle_row(ui, "N=2 bright streak guard", &mut self.cfg.stack.bright_outlier_guard_n2)
                    .on_hover_text("Suppresses sudden bright streaks (satellites/planes) even when stacking only 2 frames");
            }
        }
        if self.output_mode == OutputMode::Timelapse {
            self.keep_meteors_rows(ui);
        }
        toggle_row(ui, "Wide-angle lens mesh correction", &mut self.cfg.align.enable_local_mesh)
            .on_hover_text("Corrects residual wide-angle lens distortion (14–24mm) across image corners");
        toggle_row(ui, "Normalize sky brightness (twilight)", &mut self.cfg.stack.normalize_sky_brightness)
            .on_hover_text("Matches sky background brightness across frames during dusk/dawn/moonrise transitions");

        sub_header(ui, "Starless frames");
        toggle_row(ui, "Pass starless frames through", &mut self.cfg.passthrough.enabled).on_hover_text(
            "Daylight, twilight or cloudy frames with too few stars are passed through cleanly instead of being reported as unaligned",
        );
        if self.cfg.passthrough.enabled {
            segmented(
                ui,
                &mut self.cfg.passthrough.mode,
                &[
                    (PassthroughMode::ReferenceOnly, "Reference frame"),
                    (PassthroughMode::UnalignedBlend, "Unaligned blend"),
                ],
            )
            .on_hover_text(
                "Reference frame: the frame is passed through untouched. Unaligned blend: the window is combined without alignment (less noise, moving clouds blur).",
            );
            slider_row(
                ui,
                "Minimum stars",
                &mut self.cfg.passthrough.min_stars,
                3..=60,
                "",
                Some("A frame with fewer detected stars than this counts as starless"),
            );
        }
    }

    fn keep_meteors_rows(&mut self, ui: &mut egui::Ui) {
        let problem = self.keep_meteors_problem();
        let mut on = self.cfg.keep_meteors.is_some();
        ui.add_enabled_ui(problem.is_none(), |ui| {
            toggle_row(ui, "Keep meteors", &mut on).on_hover_text(
                "Finds the meteors of each frame and adds them back to the clean stack, so each one appears once and in full brightness. Satellites and aircraft stay removed.",
            );
        });
        self.cfg.keep_meteors = on.then_some(self.meteor_sensitivity);
        if let Some(problem) = problem {
            ui.label(egui::RichText::new(problem).small().weak());
        } else if on {
            self.meteor_sensitivity_row(ui);
        }
    }

    /// One value for the kept meteors and the meteor layers.
    pub(crate) fn meteor_sensitivity_row(&mut self, ui: &mut egui::Ui) {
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
    }
}
