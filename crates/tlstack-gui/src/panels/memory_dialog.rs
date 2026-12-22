//! "Not enough memory" dialog shown before a single image stack that would not fit in RAM.

use crate::prelude::*;

impl TlStackApp {
    pub(crate) fn show_memory_dialog(&mut self, ctx: &egui::Context) {
        let Some(short) = self.memory_dialog else {
            return;
        };
        let gb = |mb: u64| mb as f64 / 1024.0;
        let mut close = false;
        egui::Window::new("Not enough memory")
            .collapsible(false)
            .resizable(false)
            .default_width(380.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(format!(
                    "Stacking {} frames needs about {:.1} GB of RAM; {:.1} GB is free.",
                    short.frames,
                    gb(short.required_mb),
                    gb(short.available_mb)
                ));
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Choose fewer frames").clicked() {
                        self.show_frames_panel = true;
                        close = true;
                    }
                    close |= ui.button("Cancel").clicked();
                });
            });
        if close {
            self.memory_dialog = None;
        }
    }
}
