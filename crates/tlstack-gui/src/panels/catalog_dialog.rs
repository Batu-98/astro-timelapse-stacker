//! "Download the star catalog?" dialog: offered once, when the program finds no catalog.

use crate::prelude::*;
use crate::ui::icons::ph;
use crate::ui::widgets::primary_button;

impl TlStackApp {
    pub(crate) fn show_catalog_offer_dialog(&mut self, ctx: &egui::Context) {
        // Settings has the same download.
        if !self.show_catalog_offer || self.show_settings {
            return;
        }
        let mut answer = None;
        egui::Window::new("Download the star catalog?")
            .collapsible(false)
            .resizable(false)
            .default_width(400.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(
                    "With the star catalog the program can find where the camera points and give \
                     the stars their real colours. It is a one-time download of about 13 MB.",
                );
                ui.add_space(6.0);
                ui.label("Everything else works without it. You can download it later in Settings.");
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if primary_button(ui, ph::DOWNLOAD_SIMPLE, "Download", true).clicked() {
                        answer = Some(true);
                    }
                    if ui.add(egui::Button::new("Not now").min_size(egui::vec2(0.0, 32.0))).clicked() {
                        answer = Some(false);
                    }
                });
            });
        if let Some(download) = answer {
            self.answer_catalog_offer(download);
        }
    }
}
