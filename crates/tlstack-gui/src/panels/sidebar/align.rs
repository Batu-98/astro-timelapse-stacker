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
        toggle_row(ui, "Wide-angle lens mesh correction", &mut self.cfg.align.enable_local_mesh)
            .on_hover_text("Corrects residual wide-angle lens distortion (14–24mm) across image corners");
        toggle_row(ui, "Normalize sky brightness (twilight)", &mut self.cfg.stack.normalize_sky_brightness)
            .on_hover_text("Matches sky background brightness across frames during dusk/dawn/moonrise transitions");
    }
}
